use crate::{
    document::Document,
    graphics::ViewState,
    highlight::Waiting,
    layout::{
        DisplayLine, InlineSize, Mapping, anchored_row, layout, layout_with_images,
        search_segments, truncate_middle,
    },
    math::{Status, View},
    search::{self, Search, Segment},
    selection::{self, Mode, Pos, Selection},
    source::sanitize,
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{cell::RefCell, collections::HashMap, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 本文とステータスを表示できる最小の端末サイズ。
const MIN_WIDTH: u16 = 20;
const MIN_HEIGHT: u16 = 4;
/// 左右に1列ずつ余白を置く最小の端末幅。
const MARGIN_WIDTH: u16 = 40;
/// 検索語の上限（書記素）。
const SEARCH_LIMIT: usize = 256;
/// ホイール1回で動かす表示行数。
const WHEEL_LINES: usize = 3;

/// ヘルプの本文。操作の数値は定数から埋め込み、実装との食い違いを防ぐ。
fn help_text() -> String {
    format!(
        "# fumi 操作一覧\n\n読み取り専用Markdownビューア（v1）\n\nj / ↓ : 1表示行下\nk / ↑ : 1表示行上\nCtrl+d / Ctrl+u : 半画面下 / 上\nCtrl+f / PageDown : 1画面下（1行重複）\nCtrl+b / PageUp : 1画面上（1行重複）\ngg / Home : 先頭\nG / End : 末尾\n? : ヘルプを開閉\nR : 文書を再読込（ファイル入力のみ）\nq : ツールを終了（ヘルプ表示中も同じ）\nEsc : 検索語・ハイライトを解除、ヘルプから本文へ戻る\n/ : 検索入力（最大{SEARCH_LIMIT}書記素）\nn / N : 次 / 前の一致（循環）\nホイール : {WHEEL_LINES}表示行上下\nv / V : 文字 / 行のカーソルを出す（画面内の現在の一致、なければ上端の行に）\nドラッグ : 文字単位で選択\n選択中 h / l / 0 / $ : 左 / 右 / 行頭 / 行末へ\n選択中 H / M / L : 画面の上端 / 中央 / 下端の行へ\n選択中 他の移動キー : 上下へ\n選択中 Space : カーソルの位置から選択を開始（もう一度で解除）\n選択中 Enter / y : 確定して元のMarkdownをコピー\n選択中 o : 動かす端を反対側へ\n選択中 v / V : 文字と行の切替（同じキーで終了）\n選択中 Esc / Ctrl+c : 選択を終了\n検索中 Enter : 確定、Esc / Ctrl+c : 取消\n検索中 Backspace : 1書記素削除、Ctrl+u : 全消去\nCtrl+c : 割り込み終了（130）\nCtrl+z : 中断、fgで復帰\n\nヘルプでも移動できます。本文位置は変わりません。\nサイズ不足中はq / Ctrl+cで終了できます。\n\nfumi - : パイプ・リダイレクトの標準入力を表示\n--plain : 端末の画像対応の確認や画像を使わないテキストTUI\n--color auto|always|never : 色の指定\n--graphics auto|off|kitty : 数式画像の方式\n--inline-math image|text : インライン数式の表示（既定imageは対応端末で画像）\n--table-math image|text : 表のセルの数式の表示（既定image）\n--watch : ファイルの変更を監視して自動で再読込\n\n対応端末のブロック数式は画像、それ以外はTeXソースを表示します。\nインライン数式も同じ端末で画像にします（--inline-math textでTeXのまま）。\n対応端末では、最上位の段落・見出しにあるローカルのPNG/JPEG画像を表示します。\nそれ以外のMarkdown画像は代替テキストと参照先を表示します。\nリンクを開く操作はありません。"
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Exit(u8),
    Suspend,
    /// 文書の再読込（仕様3.1節）。読込は端末ループが行う。
    Reload,
    /// 選択した行の元のMarkdownをクリップボードへ書き込む（仕様4.6節）。書き込みは端末ループが行う。
    Copy(String),
}

/// 本文とヘルプで共通のスクロール操作。
#[derive(Clone, Copy, Debug)]
enum Scroll {
    Down(usize),
    Up(usize),
    Top,
    Bottom,
}

/// 文書・表示行・閲覧位置をまとめた画面。本文とヘルプは同じ操作で独立して動く。
struct Pane {
    document: Document,
    lines: Vec<DisplayLine>,
    top: usize,
    pending_g: bool,
}

impl Pane {
    fn new(document: Document) -> Self {
        Self {
            document,
            lines: Vec::new(),
            top: 0,
            pending_g: false,
        }
    }
    fn max_top(&self, viewport: usize) -> usize {
        self.lines.len().saturating_sub(viewport)
    }
    fn percentage(&self, viewport: usize) -> usize {
        percentage(self.top, self.max_top(viewport))
    }
    /// 先頭行のソース位置。再レイアウト後の閲覧位置の基準にする。
    fn anchor(&self) -> usize {
        self.lines.get(self.top).map_or(0, |l| l.source.start)
    }
    /// 表示行を作り直したものへ替え、先頭行のソース位置へ戻す。
    fn relayout(&mut self, lines: Vec<DisplayLine>, viewport: usize) {
        let anchor = self.anchor();
        self.relayout_at(lines, anchor, viewport);
    }
    /// 表示行を替え、ソース位置 `anchor` を含む行（なければ後ろで最も近い行）へ移る。
    fn relayout_at(&mut self, lines: Vec<DisplayLine>, anchor: usize, viewport: usize) {
        self.lines = lines;
        self.top = anchored_row(&self.lines, anchor).min(self.max_top(viewport));
    }
    fn clamp(&mut self, viewport: usize) {
        self.top = self.top.min(self.max_top(viewport));
    }
    fn scroll(&mut self, scroll: Scroll, viewport: usize) {
        let max = self.max_top(viewport);
        self.top = match scroll {
            Scroll::Down(n) => self.top.saturating_add(n).min(max),
            Scroll::Up(n) => self.top.saturating_sub(n),
            Scroll::Top => 0,
            Scroll::Bottom => max,
        };
    }
}

/// 本文の文書の内容から作った状態。文書を差し替えたら既定値へ戻す（仕様3.1節）。
#[derive(Default)]
struct DocumentState {
    /// 検索用の論理文字列とソース範囲。最初の検索で作る。
    search_index: Option<Vec<Segment>>,
    /// 数式・ローカル画像ごとの生成結果。キーは要素のソース開始位置。
    views: HashMap<usize, View>,
    /// 画像の生成後に戻す閲覧位置。要素のソース開始位置と画像内の行。
    deferred_image_anchor: Option<(usize, usize)>,
}

pub struct App {
    body: Pane,
    doc: DocumentState,
    /// 本文の文書の世代。差し替えるたびに増やし、古い文書から作った結果を区別する。
    generation: u64,
    /// 検索語は文書を差し替えても残し、一致は新しい文書で求め直す（仕様3.1節）。
    search: Search,
    graphics_status: Status,
    graphics_active: bool,
    /// インライン数式も画像にするか（`--inline-math image`、仕様7.4節）。
    inline_math: bool,
    /// 表のセルのインライン数式も画像にするか（`--table-math image`）。
    table_math: bool,
    warning: String,
    /// 次のキー操作まで表示するお知らせ。再読込の結果等。
    notice: String,
    help_visible: bool,
    help: Pane,
    /// 本文の選択（仕様4.6節）。選択中はキー操作を選択の範囲の変更に使う。
    selection: Option<Selection>,
    /// 左ボタンを押した本文の位置。ドラッグしたら、ここから文字単位の選択を始める。
    mouse_press: Option<Pos>,
    layout_width: usize,
    width: u16,
    height: u16,
    colors: bool,
    name: String,
    /// 最後に描いた画面の、コードの色がまだ確定していない本文の行。
    highlight_waiting: RefCell<Vec<Waiting>>,
}

impl App {
    pub fn new(document: Document, name: &str, colors: bool) -> Self {
        Self {
            body: Pane::new(document),
            doc: DocumentState::default(),
            generation: 0,
            search: Search::default(),
            graphics_status: Default::default(),
            graphics_active: false,
            inline_math: false,
            table_math: false,
            warning: String::new(),
            notice: String::new(),
            help_visible: false,
            help: Pane::new(Document::parse(help_text())),
            selection: None,
            mouse_press: None,
            layout_width: 0,
            width: 0,
            height: 0,
            colors,
            name: sanitize(name),
            highlight_waiting: RefCell::default(),
        }
    }

    /// 最後に描いた画面で色が未確定だったコードの行に、その後の計算で色が付いたか。
    /// 真なら描き直す。
    pub fn highlight_progressed(&self) -> bool {
        let waiting = self.highlight_waiting.borrow();
        !waiting.is_empty() && self.body.document.highlights.advanced(&waiting)
    }

    /// インライン数式も画像にするか、そのうち表のセルの数式も画像にするかを設定する。
    /// 画像表示の開始前に呼ぶ。`tables` は `enabled` が真のときだけ意味を持つ。
    pub fn set_inline_math(&mut self, enabled: bool, tables: bool) {
        self.inline_math = enabled;
        self.table_math = enabled && tables;
    }

    /// 本文の文書。
    pub fn document(&self) -> &Document {
        &self.body.document
    }
    /// 本文の文書の世代。
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// 本文の表示行。
    pub fn lines(&self) -> &[DisplayLine] {
        &self.body.lines
    }
    /// 本文の先頭に表示する行。ヘルプ表示中も本文の位置を返す。
    pub fn top(&self) -> usize {
        self.body.top
    }
    pub fn search(&self) -> &Search {
        &self.search
    }
    /// 本文の選択。
    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }
    /// 次のキー操作までステータスに出すお知らせを設定する。
    pub fn set_notice(&mut self, notice: &str) {
        self.notice = sanitize(notice);
    }
    pub fn help_visible(&self) -> bool {
        self.help_visible
    }
    /// 表示中の画面（本文またはヘルプ）が `gg` の2文字目を待っているか。
    pub fn pending_g(&self) -> bool {
        self.active().pending_g
    }
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }
    pub fn too_small(&self) -> bool {
        self.width < MIN_WIDTH || self.height < MIN_HEIGHT
    }
    pub fn viewport(&self) -> usize {
        usize::from(self.height.saturating_sub(1))
    }
    pub fn body_width(&self) -> usize {
        usize::from(if self.width >= MARGIN_WIDTH {
            self.width - 2
        } else {
            self.width
        })
    }
    /// 本文の左端の列。40列以上では左右に1列ずつ余白を置く。
    fn left_margin(&self) -> u16 {
        u16::from(self.width >= MARGIN_WIDTH)
    }
    pub fn view_state(&self) -> ViewState<'_> {
        ViewState {
            generation: self.generation,
            lines: &self.body.lines,
            top: self.body.top,
            rows: self.viewport(),
            width: self.body_width(),
            left: self.left_margin(),
            body_visible: !self.help_visible && !self.too_small(),
            images: self.graphics_active.then_some(&self.doc.views),
        }
    }
    /// 本文の先頭行の最大値。
    pub fn max_top(&self) -> usize {
        self.body.max_top(self.viewport())
    }
    /// 本文の閲覧位置の百分率。
    pub fn percentage(&self) -> usize {
        self.body.percentage(self.viewport())
    }
    /// 本文を指定の表示行へ移す。末尾を超える位置は末尾へ丸める。
    pub fn scroll_to(&mut self, row: usize) {
        self.doc.deferred_image_anchor = None;
        self.body.top = row.min(self.max_top());
    }

    fn active(&self) -> &Pane {
        if self.help_visible {
            &self.help
        } else {
            &self.body
        }
    }
    fn active_mut(&mut self) -> &mut Pane {
        if self.help_visible {
            &mut self.help
        } else {
            &mut self.body
        }
    }
    fn top_image(&self) -> Option<(usize, usize)> {
        self.body.lines.get(self.body.top).and_then(|l| l.image)
    }
    fn clear_pending_g(&mut self) {
        self.body.pending_g = false;
        self.help.pending_g = false;
    }

    /// 表示中の画面（本文またはヘルプ）をスクロールする。
    fn scroll(&mut self, scroll: Scroll) {
        let viewport = self.viewport();
        self.active_mut().scroll(scroll, viewport);
    }

    /// 本文の表示行を作り直し、先頭行のソース位置へ戻す。
    fn relayout(&mut self) {
        let lines = self.layout_body(self.body_width());
        let viewport = self.viewport();
        // 選択と押した位置は、同じソース位置を表示する新しい位置へ移す。
        let old = &self.body.lines;
        let source = |pos: Pos| selection::source_of(old, pos);
        let selection = self
            .selection
            .and_then(|s| Some((s, source(s.anchor)?, source(s.cursor)?)));
        let press = self.mouse_press.and_then(source);
        self.body.relayout(lines, viewport);
        let new = &self.body.lines;
        // 画像ができて元の行が画像の行になった場合は、その後の行（数式の `[math]` 等）へ移す。
        let pos = |source: usize| {
            let pos = selection::pos_of_source(new, anchored_row(new, source), source);
            selection::off_image(new, pos, true)
        };
        self.selection =
            selection.map(|(s, anchor, cursor)| s.moved(new, pos(anchor), pos(cursor)));
        self.mouse_press = press.map(pos);
    }

    /// 本文の表示行を作る。画像表示中は、ローカル画像を前後の本文から分けた行にする。
    fn layout_body(&self, width: usize) -> Vec<DisplayLine> {
        let images: Vec<_> = if self.graphics_active {
            self.body
                .document
                .local_images()
                .into_iter()
                .map(|(source, _)| source)
                .collect()
        } else {
            Vec::new()
        };
        let lines = layout_with_images(
            &self.body.document,
            width,
            self.colors,
            &images,
            &self.inline_sizes(),
        );
        self.overlay_images(lines)
    }

    /// 画像表示中に、画像ができたインライン数式の大きさ。
    fn inline_sizes(&self) -> HashMap<usize, InlineSize> {
        if !self.graphics_active || !self.inline_math {
            return HashMap::new();
        }
        self.body
            .document
            .inline_math(self.table_math)
            .into_iter()
            .filter_map(|(node, _)| match self.doc.views.get(&node.source.start) {
                Some(View::Ready(image)) => Some((
                    node.source.start,
                    InlineSize {
                        columns: image.columns,
                        rows: image.rows,
                        above: image.above,
                    },
                )),
                _ => None,
            })
            .collect()
    }

    /// 画像にする数式・ローカル画像があるか。
    pub fn has_graphics_targets(&self) -> bool {
        self.body.document.has_display_math()
            || !self.body.document.local_images().is_empty()
            || (self.inline_math && !self.body.document.inline_math(self.table_math).is_empty())
    }

    /// 本文の文書を差し替える（仕様3.1節）。文書の内容から作った状態を捨てて世代を進め、
    /// 画面上端の元ソース行番号に最も近い新しい行へ移る。範囲外なら末尾へ丸める。
    /// 検索語・入力中の検索語・ヘルプの状態は残し、一致は新しい文書で求め直す。
    pub fn replace_document(&mut self, document: Document) {
        let line = line_number(&self.body.document.source, self.body.anchor());
        let anchor = line_start(&document.source, line);
        self.body.document = document;
        self.body.pending_g = false;
        // 内容が変わるため、選択は引き継がない。
        self.selection = None;
        self.mouse_press = None;
        self.doc = DocumentState::default();
        self.generation += 1;
        if !self.search.query.is_empty() || self.search.input.is_some() {
            self.doc.search_index = Some(search_segments(&self.body.document));
        }
        if self.width > 0 {
            let body_width = self.body_width();
            let lines = self.layout_body(body_width);
            let viewport = self.viewport();
            self.body.relayout_at(lines, anchor, viewport);
            self.layout_width = body_width;
        }
        if !self.search.query.is_empty() {
            // 閲覧位置は保ち、一致へは移動しない。現在の一致は確定時と同じく画面上端以降の最初。
            self.find_matches();
        } else {
            self.search.matches.clear();
            self.search.current = None;
            self.search.index_destinations();
        }
        if self.search.input.is_some() {
            self.refresh_candidates();
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        if self.width == width && self.height == height {
            return;
        }
        // 幅が変わると画像は作り直しになるため、画像内の行は生成後に復元する。
        if let Some(image) = self.top_image() {
            self.doc.deferred_image_anchor = Some(image);
        }
        self.width = width;
        self.height = height;
        if self.too_small() {
            self.search.input = None;
            self.selection = None;
            self.mouse_press = None;
            self.help_visible = false;
            self.clear_pending_g();
            return;
        }
        let body_width = self.body_width();
        let viewport = self.viewport();
        if self.layout_width != body_width {
            self.doc.views.clear();
            self.relayout();
            let lines = layout(&self.help.document, body_width, self.colors);
            self.help.relayout(lines, viewport);
            self.layout_width = body_width;
        }
        self.body.clamp(viewport);
        self.help.clamp(viewport);
    }

    pub fn key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        self.notice.clear();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            if self.search.input.take().is_some() || self.selection.take().is_some() {
                return Action::None;
            }
            return Action::Exit(130);
        }
        if ctrl && key.code == KeyCode::Char('z') {
            return Action::Suspend;
        }
        if self.too_small() {
            if !ctrl && key.code == KeyCode::Esc {
                self.search = Search::default();
            }
            return if key.code == KeyCode::Char('q') {
                Action::Exit(0)
            } else {
                Action::None
            };
        }
        if key.modifiers.intersects(
            KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META,
        ) {
            self.clear_pending_g();
            return Action::None;
        }
        if self.search.input.is_some() {
            self.search_key(ctrl, key.code);
            return Action::None;
        }
        if self.selection.is_some() {
            return self.selection_key(ctrl, key.code);
        }
        self.view_key(ctrl, key.code)
    }

    /// 移動キーの移動量。本文・ヘルプ・選択で共通。
    fn movement(&self, ctrl: bool, code: KeyCode) -> Option<Scroll> {
        let v = self.viewport();
        let half = (v / 2).max(1);
        let page = v.saturating_sub(1).max(1);
        Some(match (ctrl, code) {
            (false, KeyCode::Char('j') | KeyCode::Down) => Scroll::Down(1),
            (false, KeyCode::Char('k') | KeyCode::Up) => Scroll::Up(1),
            (true, KeyCode::Char('d')) => Scroll::Down(half),
            (true, KeyCode::Char('u')) => Scroll::Up(half),
            (true, KeyCode::Char('f')) | (false, KeyCode::PageDown) => Scroll::Down(page),
            (true, KeyCode::Char('b')) | (false, KeyCode::PageUp) => Scroll::Up(page),
            (false, KeyCode::Home) => Scroll::Top,
            (false, KeyCode::End | KeyCode::Char('G')) => Scroll::Bottom,
            _ => return None,
        })
    }

    /// 選択中の操作（仕様4.6節）。移動キーは選択の動かす側を動かす。
    fn selection_key(&mut self, ctrl: bool, code: KeyCode) -> Action {
        self.doc.deferred_image_anchor = None;
        if std::mem::take(&mut self.body.pending_g) {
            if !ctrl && code == KeyCode::Esc {
                return Action::None;
            }
            if !ctrl && code == KeyCode::Char('g') {
                self.move_cursor(Scroll::Top);
                return Action::None;
            }
        }
        if !ctrl {
            match code {
                KeyCode::Char('q') => return Action::Exit(0),
                KeyCode::Esc => {
                    self.selection = None;
                    return Action::None;
                }
                // Vimと同じく、同じ種類のキーで取消、別の種類のキーで切り替える。
                KeyCode::Char(c @ ('v' | 'V')) => {
                    let mode = if c == 'v' { Mode::Char } else { Mode::Line };
                    match &mut self.selection {
                        Some(s) if s.mode == mode => self.selection = None,
                        Some(s) => s.mode = mode,
                        None => {}
                    }
                    return Action::None;
                }
                // Enterで確定してコピーする。Vimに慣れた利用者のため `y` も同じ。
                KeyCode::Enter | KeyCode::Char('y') => return self.copy_selection(),
                KeyCode::Char(' ') => {
                    if let Some(s) = &mut self.selection {
                        s.toggle_anchor();
                    }
                    return Action::None;
                }
                // 動かす側を選択の反対の端へ替える。
                KeyCode::Char('o') => {
                    let lines = &self.body.lines;
                    if let Some(s) = &mut self.selection {
                        s.swap(lines);
                    }
                    self.reveal_cursor();
                    return Action::None;
                }
                KeyCode::Char('h' | 'l') | KeyCode::Left | KeyCode::Right => {
                    let forward = matches!(code, KeyCode::Char('l') | KeyCode::Right);
                    let lines = &self.body.lines;
                    if let Some(s) = &mut self.selection {
                        s.move_horizontal(lines, forward);
                    }
                    return Action::None;
                }
                KeyCode::Char(c @ ('0' | '$')) => {
                    let lines = &self.body.lines;
                    if let Some(s) = &mut self.selection {
                        s.move_line_edge(lines, c == '$');
                    }
                    return Action::None;
                }
                KeyCode::Char('g') => {
                    self.body.pending_g = true;
                    return Action::None;
                }
                KeyCode::Char(c @ ('H' | 'M' | 'L')) => {
                    self.move_cursor_on_screen(c);
                    return Action::None;
                }
                _ => {}
            }
        }
        if let Some(scroll) = self.movement(ctrl, code) {
            self.move_cursor(scroll);
        }
        Action::None
    }

    /// 選択の動かす側を、Vimの `H` / `M` / `L` と同じく画面の上端・中央・下端の行へ移す。
    /// 本文はスクロールしない。文書が画面より短いときは、表示している行の中で数える。
    /// 移す先が画像の行なら、画面内の画像でない行を選ぶ（上端は下、下端は上、中央は
    /// 近い側を優先する）。
    fn move_cursor_on_screen(&mut self, key: char) {
        let lines = &self.body.lines;
        let top = self.body.top;
        let shown = self.viewport().min(lines.len().saturating_sub(top)).max(1);
        let row = match key {
            'H' => top,
            'L' => top + shown - 1,
            _ => top + (shown - 1) / 2,
        };
        let after = selection::text_row(lines, row, true);
        let before = selection::text_row(lines, row, false);
        let prefer_after = match key {
            'H' => true,
            'L' => false,
            _ => after.abs_diff(row) <= row.abs_diff(before),
        };
        let (first, second) = if prefer_after {
            (after, before)
        } else {
            (before, after)
        };
        let on_screen = |r: usize| (top..top + shown).contains(&r);
        let target = if on_screen(first) || !on_screen(second) {
            first
        } else {
            second
        };
        if let Some(s) = &mut self.selection {
            s.move_to_row(lines, target);
        }
        self.reveal_cursor();
    }

    /// 選択の動かす側を上下に動かし、その行が見えるように本文をスクロールする。
    fn move_cursor(&mut self, scroll: Scroll) {
        let lines = &self.body.lines;
        let Some(selection) = &mut self.selection else {
            return;
        };
        let last = lines.len().saturating_sub(1);
        let row = selection.cursor.row;
        let row = match scroll {
            Scroll::Down(n) => row.saturating_add(n).min(last),
            Scroll::Up(n) => row.saturating_sub(n),
            Scroll::Top => 0,
            Scroll::Bottom => last,
        };
        selection.move_to_row(lines, row);
        self.reveal_cursor();
    }

    /// 選択の動かす側の行が見えるように本文をスクロールする。
    fn reveal_cursor(&mut self) {
        let Some(cursor) = self.selection.map(|s| s.cursor.row) else {
            return;
        };
        let viewport = self.viewport().max(1);
        if cursor < self.body.top {
            self.body.top = cursor;
        } else if cursor >= self.body.top + viewport {
            self.body.top = cursor + 1 - viewport;
        }
        self.body.clamp(viewport);
    }

    /// 選択を始める位置。画面内に現在の一致があればその先頭、なければ本文の上端の行の
    /// 最初の内容（リストの記号等の後）。
    fn selection_start(&self) -> Pos {
        let lines = &self.body.lines;
        let visible = self.body.top..self.body.top + self.viewport();
        let pos = self
            .search
            .current
            .and_then(|i| self.search.matches.get(i))
            .map(|m| selection::pos_of_source(lines, anchored_row(lines, m.start()), m.start()))
            .filter(|pos| visible.contains(&pos.row))
            .unwrap_or_else(|| selection::first_content(lines, self.body.top));
        // 画像の行にはカーソルを置かない（仕様4.6節）。
        selection::off_image(lines, pos, true)
    }

    /// 選択した部分の元のMarkdownを取り出し、選択を終える。開始位置を決める前は
    /// 何もせず、Spaceを案内する。
    fn copy_selection(&mut self) -> Action {
        if self.selection.is_some_and(|s| !s.anchored) {
            self.notice = "Spaceで開始位置を決めてください".into();
            return Action::None;
        }
        let text = self.selected_text();
        self.selection = None;
        match text {
            Some(text) => Action::Copy(text),
            None => {
                self.notice = "コピーする内容がありません".into();
                Action::None
            }
        }
    }

    /// 選択に対応する元のMarkdown（仕様4.6節）。
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        selection::text(&selection, &self.body.lines, &self.body.document)
    }

    /// 検索語の入力中の操作。
    fn search_key(&mut self, ctrl: bool, code: KeyCode) {
        match (ctrl, code) {
            (false, KeyCode::Esc) => self.search.input = None,
            (false, KeyCode::Enter) => self.confirm_search(),
            (true, KeyCode::Char('u')) => {
                self.search.input = Some(String::new());
                self.refresh_candidates();
            }
            (false, KeyCode::Backspace) => {
                if let Some(input) = &mut self.search.input {
                    let end = input
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(i, _)| i);
                    input.truncate(end);
                }
                self.refresh_candidates();
            }
            (false, KeyCode::Char(c)) if !c.is_control() => self.paste(&c.to_string()),
            _ => {}
        }
    }

    /// 本文・ヘルプの閲覧中の操作。
    fn view_key(&mut self, ctrl: bool, code: KeyCode) -> Action {
        let pending = &mut self.active_mut().pending_g;
        if *pending {
            *pending = false;
            if !ctrl && code == KeyCode::Esc {
                return Action::None;
            }
            if !ctrl && code == KeyCode::Char('g') {
                self.scroll(Scroll::Top);
                return Action::None;
            }
        }
        if !ctrl {
            match code {
                KeyCode::Esc if self.help_visible => {
                    self.help_visible = false;
                    self.help.pending_g = false;
                    return Action::None;
                }
                KeyCode::Char('q') => return Action::Exit(0),
                KeyCode::Esc => {
                    self.search = Search::default();
                    return Action::None;
                }
                KeyCode::Char('?') => {
                    self.help_visible = !self.help_visible;
                    self.clear_pending_g();
                    self.help.top = 0;
                    return Action::None;
                }
                KeyCode::Char('/') if !self.help_visible => {
                    self.doc
                        .search_index
                        .get_or_insert_with(|| search_segments(&self.body.document));
                    self.search.input = Some(String::new());
                    self.search.candidates.clear();
                    self.search.limited = false;
                    return Action::None;
                }
                KeyCode::Char('R') if !self.help_visible => return Action::Reload,
                KeyCode::Char(c @ ('v' | 'V'))
                    if !self.help_visible && !self.body.lines.is_empty() =>
                {
                    let mode = if c == 'v' { Mode::Char } else { Mode::Line };
                    let start = self.selection_start();
                    self.selection = Some(Selection::new(mode, start, &self.body.lines));
                    self.reveal_cursor();
                    return Action::None;
                }
                KeyCode::Char('n' | 'N') if !self.help_visible => {
                    self.next_match(code == KeyCode::Char('N'));
                    return Action::None;
                }
                KeyCode::Char('g') => {
                    self.active_mut().pending_g = true;
                    return Action::None;
                }
                _ => {}
            }
        }
        self.doc.deferred_image_anchor = None;
        if let Some(scroll) = self.movement(ctrl, code) {
            self.scroll(scroll);
        }
        Action::None
    }

    /// 数式・ローカル画像の生成結果と、結果のない要素の扱いを設定する。表示が変わったら真。
    pub fn set_images(&mut self, views: HashMap<usize, View>, status: Status) -> bool {
        let same = self.graphics_status == status
            && self.doc.views.len() == views.len()
            && views
                .iter()
                .all(|(source, view)| match (view, self.doc.views.get(source)) {
                    (View::Ready(a), Some(View::Ready(b))) => Arc::ptr_eq(a, b),
                    (View::Failed(a), Some(View::Failed(b))) => a == b,
                    _ => false,
                });
        if same {
            return false;
        }
        let image_anchor = self.top_image().or(self.doc.deferred_image_anchor);
        if image_anchor.is_some() && status == Status::Pending {
            self.doc.deferred_image_anchor = image_anchor;
        }
        self.doc.views = views;
        self.graphics_status = status;
        if self.too_small() {
            self.layout_width = 0;
            return false;
        }
        if !self.has_graphics_targets() {
            return false;
        }
        self.relayout();
        if let Some((source, offset)) = image_anchor
            && let Some(View::Ready(image)) = self.doc.views.get(&source)
            && let Some(row) =
                self.body.lines.iter().position(|l| {
                    l.image == Some((source, offset.min(image.rows.saturating_sub(1))))
                })
        {
            self.body.top = row.min(self.max_top());
            self.doc.deferred_image_anchor = None;
        }
        true
    }

    /// 画像表示を始める。数式は生成を待つ状態から表示し直す。
    pub fn enable_graphics(&mut self) {
        self.graphics_active = true;
        self.warning.clear();
        self.set_images(HashMap::new(), Status::Pending);
    }

    /// 画像表示をやめ、ブロック数式をTeX表示へ戻す。`reason` は数式に付ける理由で、
    /// `warn` が真ならステータスにも警告として出す。
    pub fn disable_graphics(&mut self, reason: String, warn: bool) {
        self.graphics_active = false;
        self.warning = if warn { reason.clone() } else { String::new() };
        self.set_images(HashMap::new(), Status::Unavailable(reason));
    }

    /// 数式とローカル画像の表示行を、画像の行または理由のラベルにする。数式は画像の行と
    /// `[math]` に置き換え、ローカル画像は代替テキストと参照先の行の上へ画像の行を入れる。
    fn overlay_images(&self, lines: Vec<DisplayLine>) -> Vec<DisplayLine> {
        let mut targets: Vec<_> = self
            .body
            .document
            .display_math()
            .map(|(node, _)| (node.source.clone(), false))
            .collect();
        // ローカル画像は画像表示中だけ前後の本文から分けた行になり、ラベルを付ける。
        if self.graphics_active {
            targets.extend(
                self.body
                    .document
                    .local_images()
                    .into_iter()
                    .map(|(source, _)| (source, true)),
            );
            targets.sort_by_key(|(source, _)| source.start);
        }
        // 要素も表示行もソース順に並ぶ。前の要素の後ろから探せば、全体を一度の走査で済む。
        let mut edits = Vec::new();
        let mut cursor = 0;
        for (source, picture) in targets {
            let Some(start) = lines[cursor..]
                .iter()
                .position(|line| !line.source.is_empty() && source.contains(&line.source.start))
                .map(|i| cursor + i)
            else {
                continue;
            };
            let end = lines[start..]
                .iter()
                .position(|line| line.source.start >= source.end)
                .map_or(lines.len(), |i| start + i);
            cursor = end;
            let label = |text: String| {
                let mappings = vec![Mapping {
                    text: 0..text.len(),
                    source: source.clone(),
                }];
                DisplayLine::new(Line::raw(text), source.clone(), mappings)
            };
            let (kind, ready) = if picture {
                ("image", start..start)
            } else {
                ("math", start..end)
            };
            match self.doc.views.get(&source.start) {
                Some(View::Ready(image)) if self.graphics_active => {
                    let mut replacement: Vec<_> = (0..image.rows)
                        .map(|offset| DisplayLine {
                            image: Some((source.start, offset)),
                            ..DisplayLine::new(Line::raw(""), source.clone(), Vec::new())
                        })
                        .collect();
                    if !picture {
                        replacement.push(label("[math]".into()));
                    }
                    edits.push((ready, replacement));
                }
                value => {
                    let reason = match value {
                        Some(View::Failed(reason)) => Some(reason.as_str()),
                        _ => self.graphics_status.label(),
                    };
                    if let Some(reason) = reason.filter(|r| !r.is_empty()) {
                        edits.push((end..end, vec![label(format!("[{kind}: {reason}]"))]));
                    }
                }
            }
        }
        if edits.is_empty() {
            return lines;
        }
        let mut result = Vec::with_capacity(lines.len() + edits.len());
        let mut lines = lines.into_iter();
        let mut position = 0;
        for (range, replacement) in edits {
            result.extend(lines.by_ref().take(range.start - position));
            lines.by_ref().take(range.len()).for_each(drop);
            result.extend(replacement);
            position = range.end;
        }
        result.extend(lines);
        result
    }

    fn refresh_candidates(&mut self) {
        self.search.limited = false;
        self.search.candidates = search::find(
            self.doc.search_index.as_deref().unwrap_or(&[]),
            self.search.input.as_deref().unwrap_or(""),
        );
    }

    pub fn paste(&mut self, text: &str) {
        let Some(input) = &mut self.search.input else {
            return;
        };
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        let mut limited = false;
        for g in clean.graphemes(true) {
            // 結合文字を追加入力した場合も、結合後の書記素数で判定する。
            let length = input.len();
            input.push_str(g);
            if input.graphemes(true).count() > SEARCH_LIMIT {
                input.truncate(length);
                limited = true;
                break;
            }
        }
        self.refresh_candidates();
        self.search.limited = limited;
    }

    fn confirm_search(&mut self) {
        self.doc.deferred_image_anchor = None;
        let input = self.search.input.take().unwrap_or_default();
        if !input.is_empty() {
            self.search.query = input;
        }
        self.find_matches();
        self.reveal_match();
    }

    /// 検索語の一致を求め、画面上端以降の最初の一致を現在の一致にする。
    fn find_matches(&mut self) {
        self.search.matches = search::find(
            self.doc.search_index.as_deref().unwrap_or(&[]),
            &self.search.query,
        );
        self.search.index_destinations();
        let anchor = self.body.anchor();
        self.search.wrapped = false;
        self.search.current = if self.search.matches.is_empty() {
            None
        } else {
            let index = self.search.matches.partition_point(|m| m.start() < anchor);
            self.search.wrapped = index == self.search.matches.len();
            Some(index % self.search.matches.len())
        };
    }

    fn next_match(&mut self, previous: bool) {
        self.doc.deferred_image_anchor = None;
        let count = self.search.matches.len();
        if count == 0 {
            return;
        }
        let current = self.search.current.unwrap_or(0);
        self.search.wrapped = if previous {
            current == 0
        } else {
            current + 1 == count
        };
        self.search.current = Some(if previous {
            (current + count - 1) % count
        } else {
            (current + 1) % count
        });
        self.reveal_match();
    }

    fn reveal_match(&mut self) {
        if let Some(m) = self.search.current.and_then(|i| self.search.matches.get(i)) {
            let row = anchored_row(&self.body.lines, m.start());
            if row < self.body.top || row >= self.body.top + self.viewport() {
                self.body.top = row.min(self.max_top());
            }
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) {
        if self.too_small() || self.search.input.is_some() {
            return;
        }
        self.doc.deferred_image_anchor = None;
        match event.kind {
            MouseEventKind::ScrollDown => self.scroll(Scroll::Down(WHEEL_LINES)),
            MouseEventKind::ScrollUp => self.scroll(Scroll::Up(WHEEL_LINES)),
            // ヘルプは選択の対象にしない（仕様4.6節）。
            _ if self.help_visible => {}
            MouseEventKind::Down(MouseButton::Left) => {
                // クリックだけでは選択しない。前の選択は取り消す。
                self.selection = None;
                self.body.pending_g = false;
                self.mouse_press = self.body_pos(event.row, event.column, true);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(anchor) = self.mouse_press else {
                    return;
                };
                let viewport = self.viewport();
                // 本文の上端・下端（ステータス行を含む）へ引っ張ると1行ずつスクロールする。
                let row = usize::from(event.row);
                if row == 0 {
                    self.body.scroll(Scroll::Up(1), viewport);
                } else if row >= viewport {
                    self.body.scroll(Scroll::Down(1), viewport);
                }
                let row = row.min(viewport.saturating_sub(1)) as u16;
                let forward = usize::from(row) + self.body.top >= anchor.row;
                let Some(cursor) = self.body_pos(row, event.column, forward) else {
                    return;
                };
                let lines = &self.body.lines;
                // ドラッグは開始位置を決めた選択として扱う。
                let mut selection = Selection::new(Mode::Char, anchor, lines);
                selection.anchored = true;
                self.selection = Some(selection.moved(lines, anchor, cursor));
            }
            MouseEventKind::Up(MouseButton::Left) => self.mouse_press = None,
            _ => {}
        }
    }

    /// 画面の行 `row`・列 `column` にある本文の位置。文書が画面より短い場合は最終行。
    /// 画像の行なら、`forward` の向きで最も近い画像でない行の最初の内容。ステータス行は `None`。
    fn body_pos(&self, row: u16, column: u16, forward: bool) -> Option<Pos> {
        let row = usize::from(row);
        if row >= self.viewport() || self.body.lines.is_empty() {
            return None;
        }
        let row = (self.body.top + row).min(self.body.lines.len() - 1);
        let column = usize::from(column.saturating_sub(self.left_margin()));
        let pos = selection::pos_at(&self.body.lines, row, column);
        Some(selection::off_image(&self.body.lines, pos, forward))
    }

    /// 本文の表示行に、確定したコードの色と検索の一致を重ねる。
    fn highlight_line(&self, line: &DisplayLine) -> Line<'static> {
        let (code, waiting) = self.body.document.highlights.apply(line);
        if let Some(waiting) = waiting {
            self.highlight_waiting.borrow_mut().push(waiting);
        }
        let base = code.unwrap_or_else(|| line.line.clone());
        if self.search.matches.is_empty() {
            return base;
        }
        // 対応表も書記素も表示行の先頭から順に並ぶため、位置を進めながら照合する。
        let mut mappings = line.mappings.iter().peekable();
        let mut destinations = line.destinations.iter().peekable();
        let mut spans = Vec::new();
        let mut offset = 0;
        for span in &base.spans {
            for g in span.content.graphemes(true) {
                while mappings.next_if(|m| m.text.end <= offset).is_some() {}
                while destinations.next_if(|d| d.text.end <= offset).is_some() {}
                let source = mappings
                    .peek()
                    .filter(|m| m.text.contains(&offset))
                    .map(|m| &m.source);
                let destination = destinations
                    .peek()
                    .filter(|d| d.text.contains(&offset))
                    .copied();
                let hit = self.search.hit(source, destination);
                let mut style = span.style;
                // 数式の画像の下の空白を反転すると、文字色の背景に文字色の数式が重なって
                // 読めなくなる。画像の下は一致の種類によらず下線で示す。
                let formula = line.formulas.iter().any(|f| f.text.contains(&offset));
                if hit.current && !formula {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                if hit.other || (hit.current && formula) {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                spans.push(Span::styled(g.to_string(), style));
                offset += g.len();
            }
        }
        Line::from(spans)
    }

    /// 表示行の選択した部分 `selected` を反転する。行単位では本文幅まで塗る。文字単位で
    /// 選択の途中にある空の行は1セル塗る。画像の下のセルは反転しない。透明な背景の画像が
    /// 文字色の背景に重なって読めなくなるため（数式の検索の一致と同じ理由）。
    fn select_line(
        &self,
        line: Line<'static>,
        display: &DisplayLine,
        selected: std::ops::Range<usize>,
        mode: Mode,
    ) -> Line<'static> {
        // 画像だけの行（ブロックの画像、インライン数式の上下にはみ出す行）はそのまま。
        if display.image.is_some() || display.formulas.iter().any(|f| f.text.is_empty()) {
            return line;
        }
        let mut spans = Vec::new();
        let mut offset = 0;
        for span in line.spans {
            for g in span.content.graphemes(true) {
                let formula = display.formulas.iter().any(|f| f.text.contains(&offset));
                let style = if formula || !selected.contains(&offset) {
                    span.style
                } else {
                    span.style.add_modifier(Modifier::REVERSED)
                };
                spans.push(Span::styled(g.to_string(), style));
                offset += g.len();
            }
        }
        let mut line = Line::from(spans);
        let rest = match mode {
            Mode::Line => self.body_width().saturating_sub(line.width()),
            Mode::Char => usize::from(line.width() == 0),
        };
        if rest > 0 && display.formulas.is_empty() {
            line.spans.push(Span::styled(
                " ".repeat(rest),
                Style::default().add_modifier(Modifier::REVERSED),
            ));
        }
        line
    }

    pub fn status(&self) -> String {
        let width = usize::from(self.width);
        if let Some(input) = &self.search.input {
            let limited = if self.search.limited {
                format!(" 上限{SEARCH_LIMIT}書記素")
            } else {
                String::new()
            };
            let suffix = format!("  {}件{limited}", self.search.candidates.len());
            return format!(
                "/{}{}",
                truncate_middle(input, width.saturating_sub(1 + suffix.width())),
                suffix
            );
        }
        let pane = self.active();
        let percentage = format!("{}%", pane.percentage(self.viewport()));
        let pending = pane.pending_g;
        let base_extras = if self.help_visible && pending {
            " HELP g待ち"
        } else if self.help_visible {
            " HELP"
        } else if pending {
            " g待ち"
        } else if self.selection.is_some_and(|s| s.anchored) {
            " Enter コピー Esc 取消"
        } else if self.selection.is_some() {
            " Space 開始 Esc 取消"
        } else {
            " ? ヘルプ"
        };
        // 選択の状態は検索の状態と同じく、狭い画面でも最後まで残す。
        let selection = self
            .selection
            .filter(|_| !self.help_visible)
            .map(|s| {
                let kind = match s.mode {
                    Mode::Char => "文字",
                    Mode::Line => "行",
                };
                if s.anchored {
                    format!(" 選択({kind}){}行", s.rows().count())
                } else {
                    format!(" カーソル({kind})")
                }
            })
            .unwrap_or_default();
        let search_status = if !self.help_visible && !self.search.query.is_empty() {
            if self.search.matches.is_empty() {
                " 見つかりません".into()
            } else {
                format!(
                    " /{} {}/{}{}",
                    self.search.query,
                    self.search.current.map_or(0, |i| i + 1),
                    self.search.matches.len(),
                    if self.search.wrapped { " 循環" } else { "" }
                )
            }
        } else {
            String::new()
        };
        let search_status = format!("{search_status}{selection}");
        let notice = if self.help_visible || self.notice.is_empty() {
            String::new()
        } else {
            format!(" {}", self.notice)
        };
        let extras = format!(
            "{search_status}{notice}{base_extras}{}",
            if self.warning.is_empty() {
                String::new()
            } else {
                format!(" {}", self.warning)
            }
        );
        let mode = if self.graphics_active {
            "KITTY"
        } else {
            "TEXT"
        };
        // 再読込の結果等のお知らせは、検索の状態と同じく補足情報の中で最後まで残す。
        for suffix in [
            format!(" {mode} {percentage}{extras}"),
            format!(" {mode} {percentage}{search_status}{notice}"),
            format!(" {percentage}{search_status}{notice}"),
            format!(" {mode} {percentage}{search_status}"),
            format!(" {percentage}{search_status}"),
            format!(" {mode} {percentage}"),
            format!(" {percentage}"),
        ] {
            if suffix.width() <= width {
                return format!(
                    "{}{}",
                    truncate_middle(&self.name, width - suffix.width()),
                    suffix
                );
            }
        }
        truncate_middle(&percentage, width)
    }

    /// 画面を描く。描画の直前に端末サイズが変わり、`resize` で受け取ったサイズと画面が
    /// 違う場合は何も描かずに偽を返す。古いサイズの位置へ書くと画面の外を指すため。
    /// 呼び出し側は次の周回でサイズを合わせ直してから描き直す。
    pub fn draw(&self, frame: &mut Frame) -> bool {
        let area = frame.area();
        if (area.width, area.height) != (self.width, self.height) {
            return false;
        }
        if self.too_small() {
            frame.render_widget(
                Paragraph::new(truncate_middle(
                    &format!("端末サイズ不足 ({MIN_WIDTH}×{MIN_HEIGHT}以上)"),
                    usize::from(area.width),
                )),
                Rect::new(0, 0, area.width, area.height.min(1)),
            );
            return true;
        }
        let body = Rect::new(
            self.left_margin(),
            0,
            self.body_width() as u16,
            self.height - 1,
        );
        let pane = self.active();
        self.highlight_waiting.borrow_mut().clear();
        let selection = self.selection.filter(|_| !self.help_visible);
        let text: Vec<_> = pane
            .lines
            .iter()
            .enumerate()
            .skip(pane.top)
            .take(self.viewport())
            .map(|(row, l)| {
                if self.help_visible {
                    l.line.clone()
                } else if let Some(s) = selection
                    && let Some(span) = s.span(&pane.lines, row)
                {
                    self.select_line(self.highlight_line(l), l, span, s.mode)
                } else {
                    self.highlight_line(l)
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(text), body);
        frame.render_widget(
            Paragraph::new(self.status()).style(Style::default().add_modifier(Modifier::REVERSED)),
            Rect::new(0, self.height - 1, self.width, 1),
        );
        true
    }
}

/// ソース位置 `position` を含む行の番号（0始まり）。
fn line_number(source: &str, position: usize) -> usize {
    source.as_bytes()[..position.min(source.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

/// `line` 行目（0始まり）の先頭のソース位置。行がなければ文書の末尾。
fn line_start(source: &str, line: usize) -> usize {
    if line == 0 {
        return 0;
    }
    source
        .match_indices('\n')
        .nth(line - 1)
        .map_or(source.len(), |(i, _)| i + 1)
}

/// 末尾位置を100%とする百分率。スクロール不要な場合も100%。
fn percentage(top: usize, max_top: usize) -> usize {
    (100 * top).checked_div(max_top).unwrap_or(100)
}
