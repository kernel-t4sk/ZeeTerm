//! 备用屏幕回滚缓冲（支持 `screen`、`tmux`、`less` 等全屏程序内的上滑回看与搜索）。
//!
//! `alacritty_terminal` 在进入备用屏幕（`?1049h` / `?1047h` / `?47h`）后会停用内置回滚，
//! 滚出顶行的内容直接丢弃；带有状态栏（如 `screen` 的 `hardstatus`）时还常伴随 `DECSTBM 1;H-1`。
//! 这里在字节喂给解析器时跟踪滚动区域和触发滚屏的指令，把即将离开第 0 行的整行样式与文字
//! 捕获到受 `history_limit` 约束的备用屏环形缓冲里，并在离开备用屏或会话复位时清掉，
//! 既让 `screen` 内部可以上滑、选区复制、搜索，又不污染主屏幕的回滚与行号记录。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use alacritty_terminal::vte::ansi::{Color, NamedColor};

use crate::{CellSnapshot, MAX_SEARCH_MATCHES, RowSnapshot, SearchMatch};

/// 备用屏下 `CSI ?2026h` 同步更新缓冲上限（与 Alacritty 保持同一 2 MiB 上界）。
const MAX_ALT_SYNC_BYTES: usize = 2 * 1024 * 1024;
const ALT_SYNC_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_CSI_HOLD: usize = 128;
const MAX_CSI_PARAMS: usize = 32;

/// `AltScrollback` 只读访问终端网格所需的最小视图接口。
pub(crate) trait AltCaptureView {
    fn screen_rows(&self) -> usize;
    fn screen_cols(&self) -> usize;
    fn cursor_point(&self) -> (usize, usize);
    fn in_alt_screen(&self) -> bool;
    fn row_is_wrapped(&self, row: usize) -> bool;
    fn capture_line(&self, row: usize, out: &mut RowSnapshot);
}

/// `AltVteTracker` 与 `AltScrollback` 驱动解析器时所需的可变宿主接口。
pub(crate) trait AltCaptureHost: AltCaptureView {
    fn feed_raw(&mut self, bytes: &[u8]);
    fn feed_primary_slice(&mut self, bytes: &[u8], now: Option<i64>);
    fn track_primary_rows(&mut self, now: Option<i64>);
}

struct AltSync {
    bytes: Vec<u8>,
    deadline: Instant,
}

pub(crate) fn blank_cell() -> CellSnapshot {
    CellSnapshot {
        ch: ' ',
        fg: Color::Named(NamedColor::Foreground),
        bg: Color::Named(NamedColor::Background),
        bold: false,
        italic: false,
        underline: false,
        strikethrough: false,
        inverse: false,
        hidden: false,
        zerowidth: None,
        hyperlink: None,
        spacer: false,
        wide_spacer: false,
    }
}

fn is_blank_default_cell(cell: &CellSnapshot) -> bool {
    cell.ch == ' '
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell.bold
        && !cell.italic
        && !cell.underline
        && !cell.strikethrough
        && !cell.inverse
        && !cell.hidden
        && cell.zerowidth.is_none()
        && cell.hyperlink.is_none()
        && !cell.spacer
        && !cell.wide_spacer
}

pub(crate) fn rebuild_row_text(cells: &[CellSnapshot], text: &mut String) {
    text.clear();
    for cell in cells {
        if !cell.spacer {
            text.push(cell.ch);
            if let Some(zw) = &cell.zerowidth {
                text.extend(zw.iter());
            }
        }
    }
    let trimmed = text.trim_end().len();
    text.truncate(trimmed);
}

fn clear_row_snapshot(row: &mut RowSnapshot) {
    row.text.clear();
    row.cells.clear();
    row.wrapped = false;
}

/// 备用屏幕专属的有界回滚缓冲。
pub(crate) struct AltScrollback {
    enabled: bool,
    limit: usize,
    rows: VecDeque<RowSnapshot>,
    dropped: u64,
    display_offset: usize,
    scroll_top: usize,
    scroll_bottom: usize,
    scratch: RowSnapshot,
    sync: Option<AltSync>,
}

impl AltScrollback {
    pub(crate) fn new(limit: usize, screen_rows: usize) -> Self {
        Self {
            enabled: true,
            limit,
            rows: VecDeque::new(),
            dropped: 0,
            display_offset: 0,
            scroll_top: 0,
            scroll_bottom: screen_rows.saturating_sub(1),
            scratch: RowSnapshot {
                text: String::new(),
                cells: Vec::new(),
                wrapped: false,
            },
            sync: None,
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.clear();
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    pub(crate) fn display_offset(&self) -> usize {
        self.display_offset
    }

    pub(crate) fn row(&self, index: usize) -> Option<&RowSnapshot> {
        self.rows.get(index)
    }

    pub(crate) fn clear(&mut self) {
        self.rows.clear();
        self.dropped = 0;
        self.display_offset = 0;
        self.sync = None;
    }

    pub(crate) fn reset_region(&mut self, screen_rows: usize) {
        self.scroll_top = 0;
        self.scroll_bottom = screen_rows.saturating_sub(1);
    }

    fn set_decstbm(&mut self, top_param: u16, bottom_param: u16, screen_rows: usize) {
        if screen_rows == 0 {
            self.scroll_top = 0;
            self.scroll_bottom = 0;
            return;
        }
        let top_1 = if top_param == 0 {
            1
        } else {
            usize::from(top_param)
        };
        let bot_1 = if bottom_param == 0 {
            screen_rows
        } else {
            usize::from(bottom_param).min(screen_rows)
        };
        if top_1 < bot_1 {
            self.scroll_top = top_1 - 1;
            self.scroll_bottom = bot_1 - 1;
        }
    }

    fn take_recycled_row(&mut self) -> RowSnapshot {
        if self.rows.len() >= self.limit
            && let Some(mut old) = self.rows.pop_front()
        {
            self.dropped += 1;
            clear_row_snapshot(&mut old);
            return old;
        }
        RowSnapshot {
            text: String::new(),
            cells: Vec::new(),
            wrapped: false,
        }
    }

    fn push_captured(&mut self, host: &impl AltCaptureView, row_ix: usize) {
        if !self.enabled || self.limit == 0 {
            return;
        }
        let mut row = self.take_recycled_row();
        host.capture_line(row_ix, &mut row);
        self.rows.push_back(row);
        if self.display_offset > 0 {
            self.display_offset = (self.display_offset + 1).min(self.rows.len());
        }
    }

    fn commit_scratch(&mut self) {
        if !self.enabled || self.limit == 0 {
            return;
        }
        let recycled = self.take_recycled_row();
        let captured = std::mem::replace(&mut self.scratch, recycled);
        self.rows.push_back(captured);
        if self.display_offset > 0 {
            self.display_offset = (self.display_offset + 1).min(self.rows.len());
        }
    }

    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        while self.rows.len() > limit {
            self.rows.pop_front();
            self.dropped += 1;
        }
        self.display_offset = self.display_offset.min(self.rows.len());
    }

    pub(crate) fn scroll(&mut self, delta: i32) {
        let next = if delta >= 0 {
            self.display_offset
                .saturating_add(delta as usize)
                .min(self.rows.len())
        } else {
            self.display_offset
                .saturating_sub(delta.unsigned_abs() as usize)
        };
        self.display_offset = next;
    }

    pub(crate) fn scroll_to_top(&mut self) {
        self.display_offset = self.rows.len();
    }

    pub(crate) fn scroll_to_bottom(&mut self) {
        self.display_offset = 0;
    }

    pub(crate) fn scroll_to_line(&mut self, line: i32, screen_rows: usize) {
        let rows = screen_rows as i32;
        let offset = self.display_offset as i32;
        let top = -offset;
        if line >= top && line < top + rows {
            return;
        }
        let history = self.rows.len() as i32;
        self.display_offset = (rows / 2 - line).clamp(0, history) as usize;
    }

    pub(crate) fn take_expired_sync(&mut self, now: Instant) -> Option<Vec<u8>> {
        let sync = self.sync.as_ref()?;
        if now < sync.deadline {
            return None;
        }
        self.sync.take().map(|s| s.bytes)
    }

    pub(crate) fn take_sync(&mut self) -> Option<Vec<u8>> {
        self.sync.take().map(|s| s.bytes)
    }

    /// 窗口列数变化时按逻辑行重新折行，保证历史里每行长度严格等于 `new_cols`（供渲染和选中索引）。
    pub(crate) fn resize(&mut self, new_cols: usize, new_rows: usize) {
        self.reset_region(new_rows);
        if new_cols == 0 || self.limit == 0 {
            self.clear();
            return;
        }
        if self.rows.is_empty() || self.rows.iter().all(|row| row.cells.len() == new_cols) {
            return;
        }

        let old_rows = std::mem::take(&mut self.rows);
        let mut reflowed: VecDeque<RowSnapshot> = VecDeque::with_capacity(old_rows.len());
        let mut logical: Vec<(CellSnapshot, bool)> = Vec::new();

        for row in old_rows {
            let len = row.cells.len();
            for col in 0..len {
                let cell = &row.cells[col];
                if cell.spacer {
                    continue;
                }
                let is_wide = row.cells.get(col + 1).is_some_and(|next| next.wide_spacer);
                logical.push((cell.clone(), is_wide));
            }
            if !row.wrapped {
                flush_logical_line(&mut logical, new_cols, &mut reflowed);
            }
        }
        if !logical.is_empty() {
            flush_logical_line(&mut logical, new_cols, &mut reflowed);
        }

        while reflowed.len() > self.limit {
            reflowed.pop_front();
            self.dropped += 1;
        }
        self.rows = reflowed;
        self.display_offset = self.display_offset.min(self.rows.len());
    }

    /// 在备用屏历史与当前屏内做字面量搜索（支持跨软换行、宽字符与大小写开关）。
    pub(crate) fn search(
        &self,
        host: &impl AltCaptureView,
        query: &str,
        case_sensitive: bool,
    ) -> Vec<SearchMatch> {
        let screen_rows = host.screen_rows();
        let cols = host.screen_cols();
        if query.is_empty() || screen_rows == 0 || cols == 0 {
            return Vec::new();
        }
        let needle: Vec<char> = if case_sensitive {
            query.chars().collect()
        } else {
            query.chars().flat_map(char::to_lowercase).collect()
        };
        if needle.is_empty() {
            return Vec::new();
        }

        let hist_len = self.rows.len();
        let mut matches = Vec::new();
        let mut logical: Vec<(i32, usize, usize, char, Option<Box<[char]>>)> = Vec::new();
        let mut folded: Vec<(char, usize)> = Vec::new();
        let mut screen_scratch = RowSnapshot {
            text: String::new(),
            cells: Vec::with_capacity(cols),
            wrapped: false,
        };

        let total = hist_len + screen_rows;
        for idx in 0..total {
            let line = idx as i32 - hist_len as i32;
            let row_ref: &RowSnapshot = if idx < hist_len {
                match self.rows.get(idx) {
                    Some(row) => row,
                    None => continue,
                }
            } else {
                host.capture_line(idx - hist_len, &mut screen_scratch);
                &screen_scratch
            };
            push_row_cells_into_logical(row_ref, line, &mut logical);
            if !row_ref.wrapped || idx + 1 == total {
                find_matches_in_logical(
                    &mut logical,
                    &mut folded,
                    &needle,
                    case_sensitive,
                    &mut matches,
                );
                logical.clear();
                folded.clear();
                if matches.len() >= MAX_SEARCH_MATCHES {
                    break;
                }
            }
        }
        matches
    }
}

fn push_built_row(cells: Vec<CellSnapshot>, wrapped: bool, out: &mut VecDeque<RowSnapshot>) {
    let mut text = String::new();
    rebuild_row_text(&cells, &mut text);
    out.push_back(RowSnapshot {
        text,
        cells,
        wrapped,
    });
}

fn flush_logical_line(
    logical: &mut Vec<(CellSnapshot, bool)>,
    new_cols: usize,
    out: &mut VecDeque<RowSnapshot>,
) {
    while logical
        .last()
        .is_some_and(|(cell, _)| is_blank_default_cell(cell))
    {
        logical.pop();
    }
    if logical.is_empty() {
        out.push_back(RowSnapshot {
            text: String::new(),
            cells: vec![blank_cell(); new_cols],
            wrapped: false,
        });
        return;
    }
    let mut cur: Vec<CellSnapshot> = Vec::with_capacity(new_cols);
    for (mut cell, is_wide) in logical.drain(..) {
        if is_wide && new_cols < 2 {
            continue;
        }
        let needed = if is_wide { 2 } else { 1 };
        if cur.len() + needed > new_cols {
            if cur.len() < new_cols {
                cur.push(CellSnapshot {
                    spacer: true,
                    wide_spacer: false,
                    ..blank_cell()
                });
            }
            let finished = std::mem::replace(&mut cur, Vec::with_capacity(new_cols));
            push_built_row(finished, true, out);
        }
        cell.spacer = false;
        cell.wide_spacer = false;
        let spacer_fg = cell.fg;
        let spacer_bg = cell.bg;
        let spacer_link = cell.hyperlink.clone();
        cur.push(cell);
        if is_wide {
            cur.push(CellSnapshot {
                fg: spacer_fg,
                bg: spacer_bg,
                hyperlink: spacer_link,
                spacer: true,
                wide_spacer: true,
                ..blank_cell()
            });
        }
    }
    while cur.len() < new_cols {
        cur.push(blank_cell());
    }
    push_built_row(cur, false, out);
}

fn push_row_cells_into_logical(
    row: &RowSnapshot,
    line: i32,
    logical: &mut Vec<(i32, usize, usize, char, Option<Box<[char]>>)>,
) {
    let len = row.cells.len();
    for col in 0..len {
        let cell = &row.cells[col];
        if cell.spacer {
            continue;
        }
        let end_col = if col + 1 < len && row.cells[col + 1].wide_spacer {
            col + 1
        } else {
            col
        };
        logical.push((line, col, end_col, cell.ch, cell.zerowidth.clone()));
    }
}

fn find_matches_in_logical(
    logical: &mut Vec<(i32, usize, usize, char, Option<Box<[char]>>)>,
    folded: &mut Vec<(char, usize)>,
    needle: &[char],
    case_sensitive: bool,
    matches: &mut Vec<SearchMatch>,
) {
    while logical
        .last()
        .is_some_and(|(_, _, _, ch, zw)| *ch == ' ' && zw.is_none())
    {
        logical.pop();
    }
    if logical.is_empty() {
        return;
    }
    for (cell_idx, (_, _, _, ch, zw)) in logical.iter().enumerate() {
        if case_sensitive {
            folded.push((*ch, cell_idx));
            if let Some(marks) = zw {
                for &z in marks.iter() {
                    folded.push((z, cell_idx));
                }
            }
        } else {
            for lc in ch.to_lowercase() {
                folded.push((lc, cell_idx));
            }
            if let Some(marks) = zw {
                for &z in marks.iter() {
                    for lz in z.to_lowercase() {
                        folded.push((lz, cell_idx));
                    }
                }
            }
        }
    }

    let mut pos = 0usize;
    let nlen = needle.len();
    while pos + nlen <= folded.len() {
        let matched = folded[pos..pos + nlen]
            .iter()
            .zip(needle.iter())
            .all(|((ch, _), target)| ch == target);
        if matched {
            let start_idx = folded[pos].1;
            let end_idx = folded[pos + nlen - 1].1;
            let start = (logical[start_idx].0, logical[start_idx].1);
            let end = (logical[end_idx].0, logical[end_idx].2);
            matches.push(SearchMatch { start, end });
            if matches.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            pos += nlen;
        } else {
            pos += 1;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PrivCsiState {
    raw: Vec<u8>,
    params: Vec<u16>,
    cur: u16,
    has_cur: bool,
    extra_prefix: bool,
    inter: Option<u8>,
    overflow: bool,
}

impl PrivCsiState {
    fn new() -> Self {
        Self {
            raw: vec![0x1b, b'[', b'?'],
            params: Vec::new(),
            cur: 0,
            has_cur: false,
            extra_prefix: false,
            inter: None,
            overflow: false,
        }
    }
}

enum PrivCsiAction {
    Continue,
    C0(u8),
    Abort(Vec<u8>),
    RestartEsc(Vec<u8>),
    Overflow {
        flush: Vec<u8>,
        params: Vec<u16>,
        cur: u16,
        has_cur: bool,
        inter: Option<u8>,
    },
    Complete {
        raw: Vec<u8>,
        params: Vec<u16>,
        final_byte: u8,
        is_clean: bool,
    },
}

fn step_priv_csi(state: &mut PrivCsiState, byte: u8) -> PrivCsiAction {
    if is_c0_preserve(byte) {
        return PrivCsiAction::C0(byte);
    }
    if byte == 0x18 || byte == 0x1a {
        let mut flush = std::mem::take(&mut state.raw);
        flush.push(byte);
        return PrivCsiAction::Abort(flush);
    }
    if byte == 0x1b {
        let flush = std::mem::take(&mut state.raw);
        return PrivCsiAction::RestartEsc(flush);
    }
    if state.raw.len() >= MAX_CSI_HOLD {
        return PrivCsiAction::Overflow {
            flush: std::mem::take(&mut state.raw),
            params: std::mem::take(&mut state.params),
            cur: state.cur,
            has_cur: state.has_cur,
            inter: state.inter,
        };
    }
    state.raw.push(byte);
    match byte {
        b'0'..=b'9' => {
            state.has_cur = true;
            state.cur = state
                .cur
                .saturating_mul(10)
                .saturating_add(u16::from(byte - b'0'));
        }
        b';' | b':' => {
            if state.params.len() < MAX_CSI_PARAMS {
                state.params.push(if state.has_cur { state.cur } else { 0 });
            } else {
                state.overflow = true;
            }
            state.cur = 0;
            state.has_cur = false;
        }
        0x3c..=0x3f => state.extra_prefix = true,
        0x20..=0x2f => state.inter = Some(byte),
        0x40..=0x7e => {
            if state.has_cur {
                if state.params.len() < MAX_CSI_PARAMS {
                    state.params.push(state.cur);
                } else {
                    state.overflow = true;
                }
            }
            let is_clean = !state.extra_prefix && state.inter.is_none() && !state.overflow;
            return PrivCsiAction::Complete {
                raw: std::mem::take(&mut state.raw),
                params: std::mem::take(&mut state.params),
                final_byte: byte,
                is_clean,
            };
        }
        _ => {}
    }
    PrivCsiAction::Continue
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VtePhase {
    Ground,
    Esc,
    EscIntermediate,
    PrivCsi(PrivCsiState),
    Csi {
        params: Vec<u16>,
        cur: u16,
        has_cur: bool,
        private: Option<u8>,
        inter: Option<u8>,
        overflow: bool,
    },
    Osc,
    OscEsc,
    StringSkip,
    StringSkipEsc,
}

struct CompletedCsi<'a> {
    emit_prefix: bool,
    final_byte: u8,
    params: &'a [u16],
    private: Option<u8>,
    inter: Option<u8>,
    overflow: bool,
}

/// 跨批次维护轻量的 VTE 序列状态，用来在备用屏下捕获每条真正滚出顶部的行。
#[derive(Debug)]
pub(crate) struct AltVteTracker {
    phase: VtePhase,
    /// 在备用屏下暂存 `\x1b` 或 `\x1b[`，只为判定紧接着是不是 `\x1b[?2026h` / `l`。
    esc_hold: u8,
}

impl Default for AltVteTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl AltVteTracker {
    pub(crate) fn new() -> Self {
        Self {
            phase: VtePhase::Ground,
            esc_hold: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.phase = VtePhase::Ground;
        self.esc_hold = 0;
    }

    /// 把一批字节交给终端解析器：主屏走原有按片记账快路径，备用屏按行/序列边界捕获顶部滚出的行。
    pub(crate) fn feed(
        &mut self,
        bytes: &[u8],
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
        now_inst: Instant,
    ) {
        let mut i = 0usize;
        while i < bytes.len() {
            if !host.in_alt_screen() {
                if self.esc_hold == 0 && matches!(self.phase, VtePhase::Ground) {
                    if let Some(rel) = bytes[i..].iter().position(|&b| b == 0x1b) {
                        if rel > 0 {
                            let was_alt = host.in_alt_screen();
                            host.feed_primary_slice(&bytes[i..i + rel], now_unix);
                            i += rel;
                            if !was_alt && host.in_alt_screen() {
                                alt.reset_region(host.screen_rows());
                                continue;
                            }
                        }
                    } else {
                        let was_alt = host.in_alt_screen();
                        host.feed_primary_slice(&bytes[i..], now_unix);
                        if !was_alt && host.in_alt_screen() {
                            alt.reset_region(host.screen_rows());
                        }
                        break;
                    }
                }
                i += self.step_primary_byte(bytes[i], alt, host, now_unix);
                continue;
            }

            if !alt.is_enabled() {
                // 开关关闭时仍按主路径投递，防止后续包含 `?1049l` 切回主屏后漏记账。
                host.feed_primary_slice(&bytes[i..], now_unix);
                if !host.in_alt_screen() {
                    alt.clear();
                    alt.reset_region(host.screen_rows());
                    self.reset();
                }
                break;
            }

            i += self.step_alt_slice(&bytes[i..], alt, host, now_unix, now_inst);
        }
    }

    /// 重放备用屏下已经收拢完 `?2026h`..`?2026l` 的同步帧字节（不会再次进入 sync）。
    pub(crate) fn replay_alt_sync(
        &mut self,
        bytes: &[u8],
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
        now_inst: Instant,
    ) {
        self.reset();
        self.feed(bytes, alt, host, now_unix, now_inst);
    }

    /// 主屏状态步进：原样转交给 Alacritty，仅监控 `false -> true` 切进备用屏幕。
    fn step_primary_byte(
        &mut self,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) -> usize {
        let was_alt = host.in_alt_screen();
        self.advance_vte_phase_primary(byte);
        host.feed_primary_slice(&[byte], now_unix);
        if !was_alt && host.in_alt_screen() {
            alt.reset_region(host.screen_rows());
            self.esc_hold = 0;
        }
        1
    }

    fn advance_vte_phase_primary(&mut self, byte: u8) {
        if byte == 0x18 || byte == 0x1a {
            self.phase = VtePhase::Ground;
            return;
        }
        if byte == 0x1b {
            match self.phase {
                VtePhase::Osc => self.phase = VtePhase::OscEsc,
                VtePhase::StringSkip => self.phase = VtePhase::StringSkipEsc,
                _ => self.phase = VtePhase::Esc,
            }
            return;
        }
        match &mut self.phase {
            VtePhase::Ground => {}
            VtePhase::Esc => match byte {
                b'[' => {
                    self.phase = VtePhase::Csi {
                        params: Vec::new(),
                        cur: 0,
                        has_cur: false,
                        private: None,
                        inter: None,
                        overflow: false,
                    };
                }
                b']' => self.phase = VtePhase::Osc,
                b'P' | b'X' | b'^' | b'_' => self.phase = VtePhase::StringSkip,
                0x20..=0x2f => self.phase = VtePhase::EscIntermediate,
                b if is_c0_preserve(b) => {}
                _ => self.phase = VtePhase::Ground,
            },
            VtePhase::EscIntermediate => {
                if !(0x20..=0x2f).contains(&byte) && !is_c0_preserve(byte) {
                    self.phase = VtePhase::Ground;
                }
            }
            VtePhase::Csi {
                params,
                cur,
                has_cur,
                private,
                inter,
                overflow,
            } => {
                if !is_c0_preserve(byte)
                    && !step_csi_fields(byte, params, cur, has_cur, private, inter, overflow)
                {
                    self.phase = VtePhase::Ground;
                }
            }
            VtePhase::PrivCsi(_) => self.phase = VtePhase::Ground,
            VtePhase::Osc => {
                if byte == 0x07 {
                    self.phase = VtePhase::Ground;
                }
            }
            VtePhase::OscEsc | VtePhase::StringSkipEsc => {
                if byte == b'\\' {
                    self.phase = VtePhase::Ground;
                } else {
                    self.phase = VtePhase::Esc;
                    self.advance_vte_phase_primary(byte);
                }
            }
            VtePhase::StringSkip => {}
        }
    }

    fn step_alt_slice(
        &mut self,
        slice: &[u8],
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
        now_inst: Instant,
    ) -> usize {
        if alt.sync.is_some() {
            return self.step_alt_sync_byte(slice[0], alt, host, now_unix, now_inst);
        }

        if self.esc_hold == 0 && matches!(self.phase, VtePhase::Ground) {
            let b = slice[0];
            if (0x20..=0x7e).contains(&b) {
                let cols = host.screen_cols();
                let rows = host.screen_rows();
                if rows == 0 || cols == 0 {
                    host.feed_raw(&slice[..1]);
                    return 1;
                }
                let (cur_row, cur_col) = host.cursor_point();
                if cur_col + 1 < cols {
                    let max_run = (cols - 1 - cur_col).min(slice.len());
                    let run = slice[..max_run]
                        .iter()
                        .take_while(|&&ch| (0x20..=0x7e).contains(&ch))
                        .count()
                        .max(1);
                    host.feed_raw(&slice[..run]);
                    return run;
                }
                // 右边界上的可打印字符可能触发自动换行滚屏（只有滚屏时才落入历史）。
                return self.step_alt_wrap_candidate(slice[0], cur_row, cur_col, alt, host);
            }
            if b >= 0x80 {
                let (cur_row, cur_col) = host.cursor_point();
                let cols = host.screen_cols();
                let rows = host.screen_rows();
                if rows > 0 && cols > 0 && cur_col + 1 == cols {
                    return self.step_alt_wrap_candidate(b, cur_row, cur_col, alt, host);
                }
                host.feed_raw(&[b]);
                return 1;
            }
        }

        self.step_alt_byte(slice[0], alt, host, now_unix, now_inst);
        1
    }

    fn step_alt_wrap_candidate(
        &mut self,
        byte: u8,
        cur_row: usize,
        cur_col: usize,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
    ) -> usize {
        let cols = host.screen_cols();
        let may_scroll = alt.scroll_top == 0 && cur_row == alt.scroll_bottom;
        if !may_scroll {
            host.feed_raw(&[byte]);
            return 1;
        }
        host.capture_line(0, &mut alt.scratch);
        let prev_above_wrap =
            cols <= 3 && alt.scroll_bottom > 0 && host.row_is_wrapped(alt.scroll_bottom - 1);
        host.feed_raw(&[byte]);
        let (_, after_col) = host.cursor_point();
        let wrapped = after_col < cur_col
            || (cols <= 3
                && alt.scroll_bottom > 0
                && !prev_above_wrap
                && host.row_is_wrapped(alt.scroll_bottom - 1));
        if wrapped {
            alt.commit_scratch();
        }
        1
    }

    fn step_alt_byte(
        &mut self,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
        now_inst: Instant,
    ) {
        if self.esc_hold > 0 {
            self.step_alt_held_esc(byte, alt, host, now_unix);
            return;
        }

        match &mut self.phase {
            VtePhase::Ground => match byte {
                0x1b => self.esc_hold = 1,
                0x0a | 0x0b | 0x0c => feed_linefeed_captured(byte, alt, host),
                _ => host.feed_raw(&[byte]),
            },
            VtePhase::EscIntermediate => {
                if byte == 0x18 || byte == 0x1a {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                } else if byte == 0x1b {
                    self.esc_hold = 1;
                    self.phase = VtePhase::Ground;
                } else if is_c0_preserve(byte) {
                    feed_c0_preserving_phase(byte, alt, host);
                } else if (0x20..=0x2f).contains(&byte) {
                    host.feed_raw(&[byte]);
                } else {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                }
            }
            VtePhase::Esc => {
                self.phase = VtePhase::Ground;
                host.feed_raw(&[byte]);
            }
            VtePhase::PrivCsi(priv_state) => match step_priv_csi(priv_state, byte) {
                PrivCsiAction::Continue => {}
                PrivCsiAction::C0(b) => feed_c0_preserving_phase(b, alt, host),
                PrivCsiAction::Abort(flush) => {
                    host.feed_raw(&flush);
                    self.phase = VtePhase::Ground;
                }
                PrivCsiAction::RestartEsc(flush) => {
                    host.feed_raw(&flush);
                    self.phase = VtePhase::Ground;
                    self.esc_hold = 1;
                }
                PrivCsiAction::Overflow {
                    flush,
                    params,
                    cur,
                    has_cur,
                    inter,
                } => {
                    host.feed_raw(&flush);
                    self.phase = VtePhase::Csi {
                        params,
                        cur,
                        has_cur,
                        private: Some(b'?'),
                        inter,
                        overflow: true,
                    };
                    self.step_alt_byte(byte, alt, host, now_unix, now_inst);
                }
                PrivCsiAction::Complete {
                    raw,
                    params,
                    final_byte,
                    is_clean,
                } => {
                    self.phase = VtePhase::Ground;
                    if is_clean && matches!(final_byte, b'h' | b'l') && params.contains(&2026) {
                        let rest: Vec<u16> = params.into_iter().filter(|&p| p != 2026).collect();
                        if !rest.is_empty() {
                            Self::feed_priv_csi_to_host(
                                &format_priv_csi(&rest, final_byte),
                                alt,
                                host,
                                now_unix,
                            );
                        }
                        if final_byte == b'h' && host.in_alt_screen() {
                            alt.sync = Some(AltSync {
                                bytes: Vec::new(),
                                deadline: now_inst + ALT_SYNC_TIMEOUT,
                            });
                        }
                        return;
                    }
                    Self::feed_priv_csi_to_host(&raw, alt, host, now_unix);
                }
            },
            VtePhase::Csi {
                params,
                cur,
                has_cur,
                private,
                inter,
                overflow,
            } => {
                if byte == 0x18 || byte == 0x1a {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                    return;
                }
                if byte == 0x1b {
                    self.phase = VtePhase::Ground;
                    self.esc_hold = 1;
                    return;
                }
                if is_c0_preserve(byte) {
                    feed_c0_preserving_phase(byte, alt, host);
                    return;
                }
                if step_csi_fields(byte, params, cur, has_cur, private, inter, overflow) {
                    host.feed_raw(&[byte]);
                    return;
                }
                let done_params = std::mem::take(params);
                let done_private = *private;
                let done_inter = *inter;
                let done_overflow = *overflow;
                self.phase = VtePhase::Ground;
                self.finish_alt_csi(
                    CompletedCsi {
                        emit_prefix: false,
                        final_byte: byte,
                        params: &done_params,
                        private: done_private,
                        inter: done_inter,
                        overflow: done_overflow,
                    },
                    alt,
                    host,
                    now_unix,
                );
            }
            VtePhase::Osc => match byte {
                0x07 | 0x18 | 0x1a => {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                }
                0x1b => {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::OscEsc;
                }
                _ => host.feed_raw(&[byte]),
            },
            VtePhase::OscEsc | VtePhase::StringSkipEsc => {
                if byte == b'\\' {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                } else if byte == 0x1b {
                    host.feed_raw(&[byte]);
                } else {
                    self.phase = VtePhase::Ground;
                    self.step_alt_held_esc_after_byte(byte, alt, host, now_unix);
                }
            }
            VtePhase::StringSkip => match byte {
                0x18 | 0x1a => {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::Ground;
                }
                0x1b => {
                    host.feed_raw(&[byte]);
                    self.phase = VtePhase::StringSkipEsc;
                }
                _ => host.feed_raw(&[byte]),
            },
        }
    }

    fn feed_priv_csi_to_host(
        raw_bytes: &[u8],
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) {
        let was_alt = host.in_alt_screen();
        host.feed_raw(raw_bytes);
        let now_alt = host.in_alt_screen();
        if was_alt && !now_alt {
            alt.clear();
            alt.reset_region(host.screen_rows());
            host.track_primary_rows(now_unix);
        } else if !was_alt && now_alt {
            alt.reset_region(host.screen_rows());
        }
    }

    fn step_alt_held_esc(
        &mut self,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) {
        if self.esc_hold == 1 {
            if byte == b'[' {
                self.esc_hold = 2;
                return;
            }
            if byte == 0x1b {
                host.feed_raw(&[0x1b]);
                return;
            }
            if is_c0_preserve(byte) {
                feed_c0_preserving_phase(byte, alt, host);
                return;
            }
            self.esc_hold = 0;
            self.dispatch_esc_pair(true, byte, alt, host, now_unix);
            return;
        }

        // `esc_hold == 2`（手里攒着 `\x1b[`）
        if byte == b'?' {
            self.esc_hold = 0;
            self.phase = VtePhase::PrivCsi(PrivCsiState::new());
            return;
        }
        if is_c0_preserve(byte) {
            feed_c0_preserving_phase(byte, alt, host);
            return;
        }
        if byte == 0x18 || byte == 0x1a {
            self.esc_hold = 0;
            host.feed_raw(&[0x1b, b'[', byte]);
            self.phase = VtePhase::Ground;
            return;
        }
        if byte == 0x1b {
            host.feed_raw(b"\x1b[");
            self.esc_hold = 1;
            self.phase = VtePhase::Ground;
            return;
        }
        self.esc_hold = 0;
        let mut params = Vec::new();
        let mut cur = 0u16;
        let mut has_cur = false;
        let mut private = None;
        let mut inter = None;
        let mut overflow = false;
        if step_csi_fields(
            byte,
            &mut params,
            &mut cur,
            &mut has_cur,
            &mut private,
            &mut inter,
            &mut overflow,
        ) {
            host.feed_raw(&[0x1b, b'[', byte]);
            self.phase = VtePhase::Csi {
                params,
                cur,
                has_cur,
                private,
                inter,
                overflow,
            };
        } else {
            self.phase = VtePhase::Ground;
            self.finish_alt_csi(
                CompletedCsi {
                    emit_prefix: true,
                    final_byte: byte,
                    params: &params,
                    private,
                    inter,
                    overflow,
                },
                alt,
                host,
                now_unix,
            );
        }
    }

    fn step_alt_held_esc_after_byte(
        &mut self,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) {
        if byte == b'[' {
            self.phase = VtePhase::Csi {
                params: Vec::new(),
                cur: 0,
                has_cur: false,
                private: None,
                inter: None,
                overflow: false,
            };
            host.feed_raw(&[b'[']);
            return;
        }
        self.dispatch_esc_pair(false, byte, alt, host, now_unix);
    }

    fn dispatch_esc_pair(
        &mut self,
        emit_esc: bool,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) {
        let prefix: &[u8] = if emit_esc { b"\x1b" } else { b"" };
        match byte {
            b'D' | b'E' => {
                let (cur_row, _) = host.cursor_point();
                if alt.scroll_top == 0 && cur_row == alt.scroll_bottom {
                    alt.push_captured(host, 0);
                }
                if emit_esc {
                    host.feed_raw(&[0x1b, byte]);
                } else {
                    host.feed_raw(&[byte]);
                }
            }
            b'c' => {
                let was_alt = host.in_alt_screen();
                if emit_esc {
                    host.feed_raw(b"\x1bc");
                } else {
                    host.feed_raw(b"c");
                }
                alt.clear();
                alt.reset_region(host.screen_rows());
                if was_alt && !host.in_alt_screen() {
                    host.track_primary_rows(now_unix);
                }
            }
            b']' => {
                if !prefix.is_empty() {
                    host.feed_raw(prefix);
                }
                host.feed_raw(&[b']']);
                self.phase = VtePhase::Osc;
            }
            b'P' | b'X' | b'^' | b'_' => {
                if !prefix.is_empty() {
                    host.feed_raw(prefix);
                }
                host.feed_raw(&[byte]);
                self.phase = VtePhase::StringSkip;
            }
            0x20..=0x2f => {
                if !prefix.is_empty() {
                    host.feed_raw(prefix);
                }
                host.feed_raw(&[byte]);
                self.phase = VtePhase::EscIntermediate;
            }
            _ => {
                if !prefix.is_empty() {
                    host.feed_raw(prefix);
                }
                host.feed_raw(&[byte]);
            }
        }
    }

    fn finish_alt_csi(
        &mut self,
        csi: CompletedCsi<'_>,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
    ) {
        if !csi.overflow && csi.private.is_none() && csi.inter.is_none() && alt.scroll_top == 0 {
            let screen_rows = host.screen_rows();
            if csi.final_byte == b'S' && screen_rows > 0 {
                let count = csi.params.first().copied().unwrap_or(0).max(1) as usize;
                let evicted = count.min(alt.scroll_bottom + 1).min(screen_rows);
                for row_ix in 0..evicted {
                    alt.push_captured(host, row_ix);
                }
            } else if csi.final_byte == b'M' && screen_rows > 0 {
                let (cur_row, _) = host.cursor_point();
                if cur_row == 0 {
                    let count = csi.params.first().copied().unwrap_or(0).max(1) as usize;
                    let evicted = count.min(alt.scroll_bottom + 1).min(screen_rows);
                    for row_ix in 0..evicted {
                        alt.push_captured(host, row_ix);
                    }
                }
            }
        }

        let was_alt = host.in_alt_screen();
        if csi.emit_prefix {
            host.feed_raw(&[0x1b, b'[', csi.final_byte]);
        } else {
            host.feed_raw(&[csi.final_byte]);
        }
        let now_alt = host.in_alt_screen();
        if was_alt && !now_alt {
            alt.clear();
            alt.reset_region(host.screen_rows());
            host.track_primary_rows(now_unix);
            return;
        }
        if !csi.overflow && csi.private.is_none() && csi.inter.is_none() && csi.final_byte == b'r' {
            let top = csi.params.first().copied().unwrap_or(0);
            let bottom = csi.params.get(1).copied().unwrap_or(0);
            alt.set_decstbm(top, bottom, host.screen_rows());
        } else if !csi.overflow
            && csi.private.is_none()
            && csi.inter == Some(b'!')
            && csi.final_byte == b'p'
        {
            alt.reset_region(host.screen_rows());
        }
    }

    fn step_alt_sync_byte(
        &mut self,
        byte: u8,
        alt: &mut AltScrollback,
        host: &mut impl AltCaptureHost,
        now_unix: Option<i64>,
        now_inst: Instant,
    ) -> usize {
        if let Some(sync) = alt.sync.as_ref()
            && sync.bytes.len() >= MAX_ALT_SYNC_BYTES
            && let Some(buffered) = alt.take_sync()
        {
            self.replay_alt_sync(&buffered, alt, host, now_unix, now_inst);
            return 0;
        }

        if self.esc_hold == 1 {
            if byte == b'[' {
                self.esc_hold = 2;
                return 1;
            }
            if byte == 0x1b {
                push_sync_bytes(alt, &[0x1b]);
                return 1;
            }
            self.esc_hold = 0;
            push_sync_bytes(alt, &[0x1b, byte]);
            if !is_c0_preserve(byte) {
                match byte {
                    b']' => self.phase = VtePhase::Osc,
                    b'P' | b'X' | b'^' | b'_' => self.phase = VtePhase::StringSkip,
                    0x20..=0x2f => self.phase = VtePhase::EscIntermediate,
                    _ => self.phase = VtePhase::Ground,
                }
            }
            return 1;
        }
        if self.esc_hold == 2 {
            self.esc_hold = 0;
            if byte == b'?' {
                self.phase = VtePhase::PrivCsi(PrivCsiState::new());
                return 1;
            }
            push_sync_bytes(alt, &[0x1b, b'[', byte]);
            if !is_c0_preserve(byte) && byte != 0x18 && byte != 0x1a {
                if byte == 0x1b {
                    self.esc_hold = 1;
                    self.phase = VtePhase::Ground;
                } else if !(0x40..=0x7e).contains(&byte) {
                    let mut params = Vec::new();
                    let mut cur = 0u16;
                    let mut has_cur = false;
                    let mut private = None;
                    let mut inter = None;
                    let mut overflow = false;
                    if step_csi_fields(
                        byte,
                        &mut params,
                        &mut cur,
                        &mut has_cur,
                        &mut private,
                        &mut inter,
                        &mut overflow,
                    ) {
                        self.phase = VtePhase::Csi {
                            params,
                            cur,
                            has_cur,
                            private,
                            inter,
                            overflow,
                        };
                    }
                }
            }
            return 1;
        }

        match &mut self.phase {
            VtePhase::PrivCsi(priv_state) => match step_priv_csi(priv_state, byte) {
                PrivCsiAction::Continue => 1,
                PrivCsiAction::C0(b) => {
                    push_sync_bytes(alt, &[b]);
                    1
                }
                PrivCsiAction::Abort(flush) => {
                    self.phase = VtePhase::Ground;
                    push_sync_bytes(alt, &flush);
                    1
                }
                PrivCsiAction::RestartEsc(flush) => {
                    self.phase = VtePhase::Ground;
                    self.esc_hold = 1;
                    push_sync_bytes(alt, &flush);
                    1
                }
                PrivCsiAction::Overflow { flush, .. } => {
                    self.phase = VtePhase::Ground;
                    push_sync_bytes(alt, &flush);
                    push_sync_bytes(alt, &[byte]);
                    1
                }
                PrivCsiAction::Complete {
                    raw,
                    params,
                    final_byte,
                    is_clean,
                } => {
                    self.phase = VtePhase::Ground;
                    if is_clean && final_byte == b'l' && params.contains(&2026) {
                        let rest: Vec<u16> = params.into_iter().filter(|&p| p != 2026).collect();
                        if !rest.is_empty() {
                            push_sync_bytes(alt, &format_priv_csi(&rest, b'l'));
                        }
                        if let Some(buffered) = alt.take_sync() {
                            self.replay_alt_sync(&buffered, alt, host, now_unix, now_inst);
                        }
                        return 1;
                    }
                    if is_clean && final_byte == b'h' && params.contains(&2026) {
                        let rest: Vec<u16> = params.into_iter().filter(|&p| p != 2026).collect();
                        if !rest.is_empty() {
                            push_sync_bytes(alt, &format_priv_csi(&rest, b'h'));
                        }
                        return 1;
                    }
                    push_sync_bytes(alt, &raw);
                    1
                }
            },
            _ => {
                if byte == 0x1b && !matches!(self.phase, VtePhase::Osc | VtePhase::StringSkip) {
                    self.phase = VtePhase::Ground;
                    self.esc_hold = 1;
                    return 1;
                }
                self.advance_vte_phase_primary(byte);
                push_sync_bytes(alt, &[byte]);
                1
            }
        }
    }
}

fn push_sync_bytes(alt: &mut AltScrollback, slice: &[u8]) {
    if let Some(sync) = &mut alt.sync {
        sync.bytes.extend_from_slice(slice);
    }
}

fn feed_linefeed_captured(byte: u8, alt: &mut AltScrollback, host: &mut impl AltCaptureHost) {
    let (cur_row, _) = host.cursor_point();
    if alt.scroll_top == 0 && cur_row == alt.scroll_bottom {
        alt.push_captured(host, 0);
    }
    host.feed_raw(&[byte]);
}

fn feed_c0_preserving_phase(byte: u8, alt: &mut AltScrollback, host: &mut impl AltCaptureHost) {
    if matches!(byte, 0x0a..=0x0c) {
        feed_linefeed_captured(byte, alt, host);
    } else {
        host.feed_raw(&[byte]);
    }
}

fn is_c0_preserve(byte: u8) -> bool {
    matches!(byte, 0x00..=0x17 | 0x19 | 0x1c..=0x1f)
}

fn step_csi_fields(
    byte: u8,
    params: &mut Vec<u16>,
    cur: &mut u16,
    has_cur: &mut bool,
    private: &mut Option<u8>,
    inter: &mut Option<u8>,
    overflow: &mut bool,
) -> bool {
    match byte {
        b'0'..=b'9' => {
            *has_cur = true;
            *cur = cur
                .saturating_mul(10)
                .saturating_add(u16::from(byte - b'0'));
            true
        }
        b';' | b':' => {
            if params.len() < MAX_CSI_PARAMS {
                params.push(if *has_cur { *cur } else { 0 });
            } else {
                *overflow = true;
            }
            *cur = 0;
            *has_cur = false;
            true
        }
        0x3c..=0x3f => {
            if params.is_empty() && !*has_cur && private.is_none() {
                *private = Some(byte);
            } else {
                *overflow = true;
            }
            true
        }
        0x20..=0x2f => {
            if inter.is_some() {
                *overflow = true;
            } else {
                *inter = Some(byte);
            }
            true
        }
        0x40..=0x7e => {
            if *has_cur {
                if params.len() < MAX_CSI_PARAMS {
                    params.push(*cur);
                } else {
                    *overflow = true;
                }
            }
            false
        }
        _ => true,
    }
}

fn format_priv_csi(params: &[u16], final_byte: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(params.len() * 6 + 4);
    out.extend_from_slice(b"\x1b[?");
    for (idx, param) in params.iter().enumerate() {
        if idx > 0 {
            out.push(b';');
        }
        out.extend_from_slice(param.to_string().as_bytes());
    }
    out.push(final_byte);
    out
}
