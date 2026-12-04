//! 選択とコピー（仕様4.6節）。`v` / `V` で文字単位／行単位のカーソルを出し、Spaceで
//! 開始位置を決め、Enterで確定してコピーする。
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use fumi::{
    app::{Action, App},
    document::Document,
    input::{Decoder, InputEvent},
    math::{self, Request, Status, View},
    selection::Mode,
};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use std::{ops::RangeInclusive, sync::Arc};

fn key(app: &mut App, code: KeyCode) -> Action {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}
fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c));
    }
}
fn ctrl(app: &mut App, c: char) -> Action {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}
fn app(source: &str) -> App {
    let mut app = App::new(Document::parse(source.into()), "copy.md", true);
    app.resize(40, 8);
    app
}
fn row(app: &App, text: &str) -> usize {
    app.lines()
        .iter()
        .position(|l| l.text().contains(text))
        .unwrap_or_else(|| panic!("{text} の行がない"))
}
fn rows(app: &App) -> Option<RangeInclusive<usize>> {
    app.selection().map(|s| s.rows())
}
/// 本文の左端からの列 `column` を押す等のマウス操作。40列の画面は左に1列の余白がある。
fn mouse_at(app: &mut App, kind: MouseEventKind, row: u16, column: u16) {
    app.mouse(MouseEvent {
        kind,
        column: column + 1,
        row,
        modifiers: KeyModifiers::NONE,
    });
}
fn mouse(app: &mut App, kind: MouseEventKind, row: u16) {
    mouse_at(app, kind, row, 2);
}
fn find(app: &mut App, text: &str) {
    key(app, KeyCode::Char('/'));
    app.paste(text);
    key(app, KeyCode::Enter);
}
/// Enterで確定してコピーする。
fn copy(app: &mut App) -> String {
    match key(app, KeyCode::Enter) {
        Action::Copy(text) => text,
        other => panic!("コピーされない: {other:?}"),
    }
}

#[test]
fn line_selection_copies_whole_blocks_with_hidden_markup() {
    let mut app = app("# 見出し\n\n- one\n- **two**\n\n> 引用\n\n後の段落\n");
    assert_eq!(key(&mut app, KeyCode::Char('V')), Action::None);
    assert_eq!(rows(&app), Some(0..=0));
    assert_eq!(app.selection().unwrap().mode, Mode::Line);
    assert!(app.status().contains("カーソル(行)"), "{}", app.status());
    key(&mut app, KeyCode::Char(' '));
    for _ in 0..row(&app, "two") {
        key(&mut app, KeyCode::Char('j'));
    }
    assert!(app.status().contains("選択(行)"), "{}", app.status());
    assert_eq!(copy(&mut app), "# 見出し\n\n- one\n- **two**");
    assert_eq!(app.selection(), None, "コピーで選択を終える");

    // 引用だけを選ぶと記号から写す。検索の一致の行から選択を始められる。
    find(&mut app, "引用");
    keys(&mut app, "V ");
    assert_eq!(copy(&mut app), "> 引用");
}

#[test]
fn line_selection_of_wrapped_rows_copies_only_their_part() {
    let words: Vec<String> = (0..30).map(|i| format!("word{i:02}")).collect();
    let source = format!("**{}**\n", words.join(" "));
    let mut app = app(&source);
    assert!(app.lines().len() > 3, "折り返す");

    // 2行目だけ: 前後の行も同じ段落なので広げない。カーソルを動かしてから開始する。
    keys(&mut app, "Vj ");
    assert_eq!(rows(&app), Some(1..=1));
    let middle = copy(&mut app);
    let range = app.lines()[1].source.clone();
    assert_eq!(middle, source[range].trim());
    assert!(!middle.contains("**"));

    // 1行目だけ: 段落の先頭の強調記号から、その行の終わりまで。
    keys(&mut app, "V ");
    let first = copy(&mut app);
    assert!(first.starts_with("**word00"), "{first}");
    assert!(!first.ends_with("**"), "{first}");

    // 全行: 段落の末尾の強調記号まで。
    keys(&mut app, "V G");
    assert_eq!(copy(&mut app), source.trim_end());
}

#[test]
fn code_rows_copy_code_without_fences() {
    let mut app = app("前\n\n```rust\nfn a() {}\nfn b() {}\n```\n\n後\n");
    find(&mut app, "fn a");
    keys(&mut app, "V j");
    assert_eq!(copy(&mut app), "fn a() {}\nfn b() {}");
    // 文字単位ではコードの一部を写す。
    find(&mut app, "fn b");
    keys(&mut app, "v lll");
    assert_eq!(copy(&mut app), "fn b");
}

#[test]
fn char_selection_copies_part_of_a_line() {
    let mut app = app("foo **bold** [link](https://example.com) end\n");
    // 上端の行の最初の内容から始まる。
    key(&mut app, KeyCode::Char('v'));
    let selection = app.selection().unwrap();
    assert_eq!(selection.mode, Mode::Char);
    assert_eq!(selection.cursor.offset, 0);
    keys(&mut app, " ll");
    assert!(app.status().contains("選択(文字)1行"), "{}", app.status());
    assert_eq!(copy(&mut app), "foo");

    // 強調の中だけを選んでも、前後の記号を含めて写す。
    find(&mut app, "bold");
    keys(&mut app, "v lll");
    assert_eq!(copy(&mut app), "**bold**");

    // リンクの文字列だけを選ぶと、参照先の記法まで写す。
    find(&mut app, "link");
    keys(&mut app, "v lll");
    assert_eq!(copy(&mut app), "[link](https://example.com)");

    // 強調の一部だけなら記号を含めない。
    find(&mut app, "ol");
    keys(&mut app, "v l");
    assert_eq!(copy(&mut app), "ol");

    // 行の途中の語は、そのまま写す。行末の$で最後まで。
    find(&mut app, "end");
    keys(&mut app, "v $");
    assert_eq!(copy(&mut app), "end");
}

#[test]
fn char_selection_includes_nested_elements_and_code_spans() {
    let mut app = app("x **a *b* c** y `code` z\n");
    find(&mut app, "b");
    keys(&mut app, "v ");
    assert_eq!(copy(&mut app), "*b*");
    find(&mut app, "a b c");
    keys(&mut app, "v llll");
    assert_eq!(copy(&mut app), "**a *b* c**");
    find(&mut app, "code");
    keys(&mut app, "v lll");
    assert_eq!(copy(&mut app), "`code`");
    find(&mut app, "od");
    keys(&mut app, "v l");
    assert_eq!(copy(&mut app), "od");
}

#[test]
fn char_selection_starts_after_list_marker_and_copies_from_line_start() {
    let mut app = app("- 一行目\n- 二行目の**強調**\n");
    key(&mut app, KeyCode::Char('v'));
    let start = app.selection().unwrap().cursor;
    assert_eq!(
        &app.lines()[0].text()[start.offset..],
        "一行目",
        "記号の後から"
    );
    keys(&mut app, " j$");
    assert_eq!(copy(&mut app), "- 一行目\n- 二行目の**強調**");
}

#[test]
fn char_selection_keeps_column_across_rows_and_h_l_stay_in_row() {
    let mut app = app("abcdef\n\nab\n\nabcdef\n");
    key(&mut app, KeyCode::Char('v'));
    keys(&mut app, " llll");
    let column = app.selection().unwrap().cursor.offset;
    assert_eq!(column, 4);
    keys(&mut app, "jj");
    let short = app.selection().unwrap().cursor;
    assert_eq!((short.row, short.offset), (2, 1), "短い行では行末");
    keys(&mut app, "jj");
    assert_eq!(app.selection().unwrap().cursor.offset, 4, "列を保つ");
    keys(&mut app, "llllllll");
    assert_eq!(app.selection().unwrap().cursor.offset, 5, "行末で止まる");
    keys(&mut app, "0");
    assert_eq!(app.selection().unwrap().cursor.offset, 0);
    key(&mut app, KeyCode::Char('h'));
    assert_eq!(app.selection().unwrap().cursor.offset, 0, "行頭で止まる");
    // 始めた位置（1行目の先頭）から5行目の先頭まで。
    assert_eq!(copy(&mut app), "abcdef\n\nab\n\na");
}

#[test]
fn v_and_shift_v_switch_or_cancel_like_vim() {
    let mut app = app("abc\n\ndef\n");
    key(&mut app, KeyCode::Char('v'));
    keys(&mut app, " ljj");
    key(&mut app, KeyCode::Char('V'));
    assert_eq!(app.selection().unwrap().mode, Mode::Line, "vからVへ");
    assert_eq!(copy(&mut app), "abc\n\ndef");
    key(&mut app, KeyCode::Char('V'));
    key(&mut app, KeyCode::Char('v'));
    assert_eq!(app.selection().unwrap().mode, Mode::Char, "Vからvへ");
    key(&mut app, KeyCode::Char('v'));
    assert_eq!(app.selection(), None, "同じキーで取消");
    key(&mut app, KeyCode::Char('V'));
    key(&mut app, KeyCode::Char('V'));
    assert_eq!(app.selection(), None);
}

#[test]
fn cursor_moves_freely_until_space_and_enter_needs_a_start() {
    let mut app = app("- 一行目\n- 二行目\n- 三行目\n");
    // ステータスのお知らせが省略されない幅にする。
    app.resize(100, 8);
    key(&mut app, KeyCode::Char('v'));
    assert!(!app.selection().unwrap().anchored);
    // 開始前は範囲が広がらず、カーソルだけが動く。
    keys(&mut app, "jl");
    let selection = app.selection().unwrap();
    assert_eq!(selection.anchor, selection.cursor);
    assert_eq!(rows(&app), Some(1..=1));
    // 開始前のEnterはコピーせず案内する。
    assert_eq!(key(&mut app, KeyCode::Enter), Action::None);
    assert!(app.status().contains("Space"), "{}", app.status());
    assert!(app.selection().is_some(), "選択は続く");
    // Spaceで開始し、もう一度で解除してカーソルだけに戻る。
    keys(&mut app, " j");
    assert_eq!(rows(&app), Some(1..=2));
    assert!(app.status().contains("選択(文字)2行"), "{}", app.status());
    key(&mut app, KeyCode::Char(' '));
    assert!(!app.selection().unwrap().anchored);
    assert_eq!(rows(&app), Some(2..=2));
    // 開始し直して確定する。oで動かす端を替えられる。yでも確定できる。
    keys(&mut app, " kko");
    let selection = app.selection().unwrap();
    assert_eq!((selection.cursor.row, selection.anchor.row), (2, 0));
    match key(&mut app, KeyCode::Char('y')) {
        // 1行目の「行」から3行目の「行」まで（カーソルは「一」の右へ1つ動かしていた）。
        Action::Copy(text) => assert_eq!(text, "行目\n- 二行目\n- 三行"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn copied_text_drops_control_characters() {
    let mut app = app("a\u{1b}]52;c;eA==\u{7}b\tc\n");
    keys(&mut app, "V ");
    assert_eq!(copy(&mut app), "a]52;c;eA==b\tc");
}

#[test]
fn cancel_quit_and_ignored_keys_while_selecting() {
    let mut app = app(&"paragraph\n\n".repeat(30));
    for cancel in [
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        key(&mut app, KeyCode::Char('v'));
        assert!(app.selection().is_some());
        assert_eq!(app.key(cancel), Action::None, "{cancel:?}");
        assert_eq!(app.selection(), None, "{cancel:?}");
    }
    keys(&mut app, "V ");
    // 検索・ヘルプ・再読込は選択中は受け付けない。
    for c in ['/', '?', 'R', 'n'] {
        assert_eq!(key(&mut app, KeyCode::Char(c)), Action::None);
    }
    assert!(app.search().input.is_none());
    assert!(!app.help_visible());
    assert!(app.selection().is_some());
    // gg・G・Ctrl+dで動かす側の行が動き、見える位置へスクロールする。
    key(&mut app, KeyCode::Char('G'));
    let last = app.lines().len() - 1;
    assert_eq!(rows(&app), Some(0..=last));
    assert_eq!(app.top(), app.max_top());
    key(&mut app, KeyCode::Char('g'));
    assert!(app.status().contains("g待ち"));
    key(&mut app, KeyCode::Char('g'));
    assert_eq!(rows(&app), Some(0..=0));
    assert_eq!(app.top(), 0);
    ctrl(&mut app, 'd');
    assert_eq!(rows(&app), Some(0..=3));
    assert_eq!(key(&mut app, KeyCode::Char('q')), Action::Exit(0));
}

#[test]
fn ctrl_c_still_exits_without_selection_and_help_cannot_select() {
    let mut app = app("text\n");
    key(&mut app, KeyCode::Char('?'));
    key(&mut app, KeyCode::Char('v'));
    key(&mut app, KeyCode::Char('V'));
    assert_eq!(app.selection(), None);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 2);
    assert_eq!(app.selection(), None);
    key(&mut app, KeyCode::Esc);
    assert_eq!(ctrl(&mut app, 'c'), Action::Exit(130));
}

#[test]
fn selection_starts_at_visible_current_match() {
    let mut app = app("one\n\ntwo\n\nthree four\n");
    find(&mut app, "four");
    keys(&mut app, "V ");
    let three = row(&app, "three");
    assert_eq!(rows(&app), Some(three..=three));
    assert_eq!(copy(&mut app), "three four");
    key(&mut app, KeyCode::Char('v'));
    assert_eq!(app.selection().unwrap().cursor.offset, "three ".len());
}

#[test]
fn mouse_drag_selects_characters_and_click_does_not() {
    let mut app = app(&(0..40)
        .map(|i| format!("line{i:02}\n\n"))
        .collect::<String>());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 1);
    assert_eq!(app.selection(), None, "クリックだけでは選択しない");

    // 1行目の3文字目から3行目の5文字目まで。
    mouse_at(&mut app, MouseEventKind::Down(MouseButton::Left), 0, 2);
    mouse_at(&mut app, MouseEventKind::Drag(MouseButton::Left), 2, 4);
    let selection = app.selection().unwrap();
    assert_eq!(selection.mode, Mode::Char);
    assert_eq!(selection.rows(), 0..=2);
    mouse_at(&mut app, MouseEventKind::Up(MouseButton::Left), 2, 4);
    assert!(app.selection().is_some(), "離しても選択は残る");
    assert_eq!(copy(&mut app), "ne00\n\nline0");

    // 押した位置より前へも伸ばせる。行末より右は行末。
    mouse_at(&mut app, MouseEventKind::Down(MouseButton::Left), 2, 1);
    mouse_at(&mut app, MouseEventKind::Drag(MouseButton::Left), 0, 30);
    assert_eq!(copy(&mut app), "0\n\nli");

    // ステータス行まで引っ張ると1行ずつスクロールして伸ばす。
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 0);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 7);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 7);
    assert_eq!(app.top(), 2);
    assert_eq!(rows(&app), Some(0..=8));
    // 上端へ戻すと上へスクロールする。
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 0);
    assert_eq!(app.top(), 1);
    assert_eq!(rows(&app), Some(0..=1));

    // ステータス行を押してもドラッグは始まらない。押し直すと前の選択は消える。
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 7);
    assert_eq!(app.selection(), None);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 3);
    assert_eq!(app.selection(), None);
}

#[test]
fn selections_are_drawn_reversed() {
    let mut app = app("short text\n\nnext\n");
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    let reversed = |terminal: &Terminal<TestBackend>, x: u16, y: u16| {
        terminal.backend().buffer()[(x, y)]
            .modifier
            .contains(Modifier::REVERSED)
    };
    // 行単位: 本文幅まで塗る。
    key(&mut app, KeyCode::Char('V'));
    terminal.draw(|f| assert!(app.draw(f))).unwrap();
    for x in 1..39 {
        assert!(reversed(&terminal, x, 0), "列{x}");
    }
    assert!(!reversed(&terminal, 1, 2));
    // 文字単位のカーソル: カーソルの文字だけ。
    keys(&mut app, "vll");
    terminal.draw(|f| assert!(app.draw(f))).unwrap();
    assert!(!reversed(&terminal, 1, 0) && !reversed(&terminal, 2, 0));
    assert!(reversed(&terminal, 3, 0) && !reversed(&terminal, 4, 0));
    // 文字単位の選択: 選んだ文字だけ。
    keys(&mut app, "0 ll");
    terminal.draw(|f| assert!(app.draw(f))).unwrap();
    assert!((1..4).all(|x| reversed(&terminal, x, 0)));
    assert!(!reversed(&terminal, 4, 0));
    // 選択の途中の空の行は1セル塗る。
    keys(&mut app, "jj");
    terminal.draw(|f| assert!(app.draw(f))).unwrap();
    assert!(reversed(&terminal, 1, 1));
    assert!(!reversed(&terminal, 2, 1));
    assert!(reversed(&terminal, 1, 2) && reversed(&terminal, 3, 2));
    assert!(!reversed(&terminal, 4, 2));
}

#[test]
fn resize_keeps_selection_on_same_content() {
    let text: String = (0..20).map(|i| format!("段落{i}の文章。")).collect();
    let mut app = app(&format!("{text}\n\n最後の行\n"));
    find(&mut app, "後の");
    keys(&mut app, "v l");
    app.resize(60, 8);
    let last = row(&app, "最後");
    assert_eq!(rows(&app), Some(last..=last));
    assert_eq!(copy(&mut app), "後の");
}

#[test]
fn reload_cancels_selection() {
    let mut app = app("a\n");
    key(&mut app, KeyCode::Char('v'));
    app.replace_document(Document::parse("b\n".into()));
    assert_eq!(app.selection(), None);
}

#[test]
fn decoder_reports_left_button_press_drag_and_release() {
    let mut decoder = Decoder::default();
    decoder.feed(b"\x1b[<0;3;2M\x1b[<32;4;3M\x1b[<36;4;4M\x1b[<0;4;4m\x1b[<2;1;1M\x1b[<1;1;1M");
    let mut kinds = Vec::new();
    while let Some(event) = decoder.events.pop_front() {
        match event {
            InputEvent::User(Event::Mouse(m)) => kinds.push((m.kind, m.row)),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(
        kinds,
        [
            (MouseEventKind::Down(MouseButton::Left), 1),
            (MouseEventKind::Drag(MouseButton::Left), 2),
            (MouseEventKind::Drag(MouseButton::Left), 3),
            (MouseEventKind::Up(MouseButton::Left), 3),
        ]
    );
}

/// ソース位置 `source` のブロック数式 `\frac{1}{2}` を画像にする。
fn show_math_image(app: &mut App, source: usize) {
    let image = math::render(&Request {
        tex: r"\frac{1}{2}".into(),
        width: 38,
        cell: (10, 20),
        foreground: [235; 3],
        monochrome: false,
        inline: false,
    })
    .unwrap();
    app.enable_graphics();
    app.set_images(
        [(source, View::Ready(Arc::new(image)))].into(),
        Status::Idle,
    );
}

/// ブロック数式を画像にした文書。数式の画像の行の範囲と `[math]` の行を返す。
fn math_app() -> (App, RangeInclusive<usize>, usize) {
    let mut app = App::new(
        Document::parse("before\n\n$$ \\frac{1}{2} $$\n\nafter\n".into()),
        "copy.md",
        true,
    );
    app.resize(40, 20);
    let source = app.document().source.find("$$").unwrap();
    show_math_image(&mut app, source);
    let images: Vec<_> = (0..app.lines().len())
        .filter(|&r| app.lines()[r].image.is_some())
        .collect();
    assert!(images.len() >= 2, "数式が画像の行になる");
    let label = row(&app, "[math]");
    (app, images[0]..=*images.last().unwrap(), label)
}

#[test]
fn cursor_skips_block_math_image_rows() {
    let (mut app, images, label) = math_app();
    assert_eq!(*images.end() + 1, label);
    key(&mut app, KeyCode::Char('v'));
    let cursor = |app: &App| app.selection().unwrap().cursor.row;
    // 画像の直前の行から下へ動かすと、画像の行を飛ばして `[math]` の行へ移る。
    while cursor(&app) + 1 < *images.start() {
        key(&mut app, KeyCode::Char('j'));
    }
    key(&mut app, KeyCode::Char('j'));
    assert_eq!(cursor(&app), label);
    // 上へも画像の行を飛ばす。
    key(&mut app, KeyCode::Char('k'));
    assert_eq!(cursor(&app), *images.start() - 1);
    // 半画面の移動で画像の行に止まる場合も、同じ向きの次の行へ。
    key(&mut app, KeyCode::Char('0'));
    ctrl(&mut app, 'd');
    assert!(app.lines()[cursor(&app)].image.is_none());
    key(&mut app, KeyCode::Esc);

    // 行単位で数式をまたいで選ぶと、数式のTeXも写す。
    keys(&mut app, "V G");
    assert_eq!(copy(&mut app), "before\n\n$$ \\frac{1}{2} $$\n\nafter");
    // `[math]` の行だけで数式を写せる。
    find(&mut app, "frac");
    key(&mut app, KeyCode::Char('V'));
    assert_eq!(
        cursor(&app),
        label,
        "一致が画像の中でもカーソルは `[math]` の行"
    );
    key(&mut app, KeyCode::Char(' '));
    assert_eq!(copy(&mut app), "$$ \\frac{1}{2} $$");
}

#[test]
fn mouse_on_block_math_image_rows_moves_to_text_rows() {
    let (mut app, images, label) = math_app();
    let image_row = *images.start() as u16;
    // 画像の行を押すと `[math]` の行から始まる。
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), image_row);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        label as u16 + 2,
    );
    assert_eq!(app.selection().unwrap().anchor.row, label);
    // 上へ画像の行までドラッグすると、画像の上の行まで。
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        label as u16 + 2,
    );
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), image_row);
    assert_eq!(app.selection().unwrap().cursor.row, *images.start() - 1);
}

#[test]
fn cursor_leaves_rows_that_become_images() {
    let mut app = App::new(
        Document::parse("before\n\n$$ \\frac{1}{2} $$\n\nafter\n".into()),
        "copy.md",
        true,
    );
    app.resize(40, 20);
    find(&mut app, "frac");
    key(&mut app, KeyCode::Char('v'));
    let source = app.document().source.find("$$").unwrap();
    show_math_image(&mut app, source);
    let cursor = app.selection().unwrap().cursor.row;
    assert!(app.lines()[cursor].image.is_none());
    assert_eq!(cursor, row(&app, "[math]"));
}

#[test]
fn shift_h_m_l_move_cursor_to_screen_top_middle_bottom() {
    let source: String = (0..30).map(|i| format!("- item{i:02}\n")).collect();
    let mut app = app(&source);
    let viewport = app.viewport();
    app.scroll_to(10);
    let cursor = |app: &App| app.selection().unwrap().cursor.row;
    keys(&mut app, "V");
    assert_eq!(cursor(&app), 10);

    // 本文はスクロールせず、画面の下端・中央・上端の行へ移る。
    keys(&mut app, "L");
    assert_eq!(cursor(&app), 10 + viewport - 1);
    keys(&mut app, "M");
    assert_eq!(cursor(&app), 10 + (viewport - 1) / 2);
    keys(&mut app, "H");
    assert_eq!(cursor(&app), 10);
    assert_eq!(app.top(), 10, "スクロールしない");

    // 開始位置を決めた後は選択を広げる。
    keys(&mut app, " L");
    assert_eq!(rows(&app), Some(10..=10 + viewport - 1));
    let text = copy(&mut app);
    assert!(text.starts_with("- item10\n"), "{text}");
    assert!(
        text.ends_with(&format!("- item{:02}", 10 + viewport - 1)),
        "{text}"
    );

    // 文字単位でも同じ。列は保つ。
    keys(&mut app, "vll");
    let before = app.selection().unwrap().cursor;
    keys(&mut app, "L");
    let after = app.selection().unwrap().cursor;
    assert_eq!(after.row, 10 + viewport - 1);
    assert_eq!(after.offset, before.offset, "同じ列");
    assert!(app.lines()[after.row].text()[after.offset..].starts_with("em"));
}

#[test]
fn shift_h_m_l_count_only_shown_rows_of_short_documents() {
    let mut app = app("- a\n- b\n- c\n");
    assert!(app.viewport() > 3);
    let cursor = |app: &App| app.selection().unwrap().cursor.row;
    keys(&mut app, "vL");
    assert_eq!(cursor(&app), 2);
    keys(&mut app, "M");
    assert_eq!(cursor(&app), 1);
    keys(&mut app, "H");
    assert_eq!(cursor(&app), 0);
    // 選択していないときは何もしない。
    key(&mut app, KeyCode::Esc);
    keys(&mut app, "HML");
    assert_eq!(app.selection(), None);
    assert_eq!(app.top(), 0);
}

#[test]
fn shift_h_m_l_skip_block_math_image_rows_within_screen() {
    let (mut app, images, label) = math_app();
    let cursor = |app: &App| app.selection().unwrap().cursor.row;
    let last = app.lines().len() - 1;
    assert!(last < app.viewport(), "文書全体が画面に収まる");
    keys(&mut app, "vL");
    assert_eq!(cursor(&app), last);
    // 中央が画像の行でも、画面内の画像でない行へ移る。
    let middle = last / 2;
    assert!(
        images.contains(&middle),
        "中央が画像の行: {middle} {images:?}"
    );
    keys(&mut app, "M");
    let nearer = if *images.end() + 1 - middle <= middle - (*images.start() - 1) {
        label
    } else {
        *images.start() - 1
    };
    assert_eq!(cursor(&app), nearer);
    assert!(app.lines()[cursor(&app)].image.is_none());
}
