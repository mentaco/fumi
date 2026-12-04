//! 本文の選択（仕様4.6節）。文字単位（`v`）と行単位（`V`）を持つ。`v` / `V` でカーソルを
//! 出し、Spaceで開始位置を決めてから範囲を伸ばす。位置は表示行の番号と、その表示行の
//! 文字列内のバイト位置で表す。写す内容は、選択した表示に対応する元のMarkdown。
use crate::{
    clipboard,
    document::{Document, Kind, Node},
    layout::DisplayLine,
};
use pulldown_cmark::Tag;
use std::ops::{Range, RangeInclusive};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 文字単位（`v`、マウスのドラッグ）。
    Char,
    /// 行単位（`V`）。
    Line,
}

/// 表示行 `row` の文字列内のバイト位置 `offset`。`offset` は選択の単位（書記素、または
/// インライン数式の画像の下の空白全体）の先頭を指す。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub row: usize,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub mode: Mode,
    /// 開始位置を決めたか。決める前はカーソルだけで、`anchor` は `cursor` と同じ。
    pub anchored: bool,
    /// 選択を始めた位置。
    pub anchor: Pos,
    /// 移動キーやドラッグで動かす側の位置。
    pub cursor: Pos,
    /// 上下の移動で保つ表示上の列。`$` の後は行末を保つため `usize::MAX`。
    pub column: usize,
}

impl Selection {
    pub fn new(mode: Mode, pos: Pos, lines: &[DisplayLine]) -> Self {
        Self {
            mode,
            anchored: false,
            anchor: pos,
            cursor: pos,
            column: column_of(lines, pos),
        }
    }
    /// 種類を保ったまま、両端を `anchor` と `cursor` へ替えたもの。
    pub fn moved(&self, lines: &[DisplayLine], anchor: Pos, cursor: Pos) -> Self {
        Self {
            anchor,
            cursor,
            column: column_of(lines, cursor),
            ..*self
        }
    }
    pub fn start(&self) -> Pos {
        self.anchor.min(self.cursor)
    }
    pub fn end(&self) -> Pos {
        self.anchor.max(self.cursor)
    }
    pub fn rows(&self) -> RangeInclusive<usize> {
        self.start().row..=self.end().row
    }

    /// 表示行 `row` で選択に入る文字列のバイト範囲。行単位では行全体。
    pub fn span(&self, lines: &[DisplayLine], row: usize) -> Option<Range<usize>> {
        if !self.rows().contains(&row) {
            return None;
        }
        let line = lines.get(row)?;
        let length = line.text().len();
        if self.mode == Mode::Line {
            return Some(0..length);
        }
        let (start, end) = (self.start(), self.end());
        let from = if row == start.row { start.offset } else { 0 };
        let to = if row == end.row {
            units(line)
                .into_iter()
                .find(|u| u.text.start == end.offset)
                .map_or(end.offset, |u| u.text.end)
        } else {
            length
        };
        Some(from.min(to)..to)
    }

    /// 動かす側を `cursor` へ移す。左右の移動では保つ列も替える。
    fn place(&mut self, lines: &[DisplayLine], cursor: Pos, keep_column: bool) {
        self.cursor = cursor;
        if !self.anchored {
            self.anchor = cursor;
        }
        if !keep_column {
            self.column = column_of(lines, cursor);
        }
    }

    /// 動かす側を表示行 `row` へ移し、保っている列に最も近い位置にする。画像の行なら、
    /// 動かす向きにある最も近い画像でない行へ移す。
    pub fn move_to_row(&mut self, lines: &[DisplayLine], row: usize) {
        let row = row.min(lines.len().saturating_sub(1));
        let row = text_row(lines, row, row >= self.cursor.row);
        let offset = lines
            .get(row)
            .map_or(0, |l| offset_at_column(l, self.column));
        self.place(lines, Pos { row, offset }, true);
    }

    /// 動かす側を同じ表示行の前（`forward` が偽）／次の単位へ移す。行の端では動かない。
    pub fn move_horizontal(&mut self, lines: &[DisplayLine], forward: bool) {
        let Some(line) = lines.get(self.cursor.row) else {
            return;
        };
        let units = units(line);
        let index = units
            .iter()
            .position(|u| u.text.start >= self.cursor.offset)
            .unwrap_or(units.len());
        let target = if forward {
            units.get(index + 1)
        } else {
            index.checked_sub(1).and_then(|i| units.get(i))
        };
        if let Some(unit) = target {
            let pos = Pos {
                row: self.cursor.row,
                offset: unit.text.start,
            };
            self.place(lines, pos, false);
        }
    }

    /// 動かす側を表示行の先頭（`end` が偽）／末尾の単位へ移す。
    pub fn move_line_edge(&mut self, lines: &[DisplayLine], end: bool) {
        let Some(line) = lines.get(self.cursor.row) else {
            return;
        };
        let offset = if end {
            units(line).last().map_or(0, |u| u.text.start)
        } else {
            0
        };
        self.place(
            lines,
            Pos {
                row: self.cursor.row,
                offset,
            },
            false,
        );
        if end {
            self.column = usize::MAX;
        }
    }

    /// 動かす側を選択の反対の端へ替える。
    pub fn swap(&mut self, lines: &[DisplayLine]) {
        std::mem::swap(&mut self.anchor, &mut self.cursor);
        self.column = column_of(lines, self.cursor);
    }

    /// カーソルの位置を開始位置に決める。決めた後なら開始位置を外し、カーソルだけに戻す。
    pub fn toggle_anchor(&mut self) {
        self.anchored = !self.anchored;
        self.anchor = self.cursor;
    }
}

/// 行全体を使う画像（ブロック数式・ローカル画像）の行か。カーソルを置かない。数式は
/// 画像の下の `[math]` の行、ローカル画像は代替テキストの行が同じ要素を指す。
fn is_image(lines: &[DisplayLine], row: usize) -> bool {
    lines.get(row).is_some_and(|l| l.image.is_some())
}

/// `row` が画像の行なら、`forward` の向きで最も近い画像でない行。その向きになければ
/// 逆の向き、どちらにもなければ `row` のまま。
pub fn text_row(lines: &[DisplayLine], row: usize, forward: bool) -> usize {
    if !is_image(lines, row) {
        return row;
    }
    let after = (row + 1..lines.len()).find(|&r| !is_image(lines, r));
    let before = (0..row).rev().find(|&r| !is_image(lines, r));
    let (first, second) = if forward {
        (after, before)
    } else {
        (before, after)
    };
    first.or(second).unwrap_or(row)
}

/// 位置 `pos` が画像の行なら、`forward` の向きで最も近い画像でない行の最初の内容へ移す。
pub fn off_image(lines: &[DisplayLine], pos: Pos, forward: bool) -> Pos {
    if is_image(lines, pos.row) {
        first_content(lines, text_row(lines, pos.row, forward))
    } else {
        pos
    }
}

/// 選択の単位。表示行の文字列内の範囲と、対応するソース範囲（ないものは `None`）。
#[derive(Clone, Debug)]
struct Unit {
    text: Range<usize>,
    width: usize,
    source: Option<Range<usize>>,
}

/// 表示行の選択の単位。書記素ごと。インライン数式の画像の下の空白は全体で一つにする。
fn units(line: &DisplayLine) -> Vec<Unit> {
    let text = line.text();
    let mut result = Vec::new();
    let mut formula_end = 0;
    for (offset, g) in text.grapheme_indices(true) {
        if offset < formula_end {
            continue;
        }
        let range = line
            .formulas
            .iter()
            .find(|f| f.text.contains(&offset))
            .map_or(offset..offset + g.len(), |f| {
                formula_end = f.text.end;
                f.text.clone()
            });
        let source = line
            .mappings
            .iter()
            .find(|m| m.text.contains(&range.start))
            .map(|m| m.source.clone())
            .filter(|s| !s.is_empty());
        result.push(Unit {
            width: text[range.clone()].width(),
            text: range,
            source,
        });
    }
    result
}

/// 表示上の列 `column` を含む単位の先頭。行末より右なら最後の単位、空の行なら0。
fn offset_at_column(line: &DisplayLine, column: usize) -> usize {
    let mut used = 0;
    let units = units(line);
    for unit in &units {
        used += unit.width;
        if column < used {
            return unit.text.start;
        }
    }
    units.last().map_or(0, |u| u.text.start)
}

fn column_of(lines: &[DisplayLine], pos: Pos) -> usize {
    lines.get(pos.row).map_or(0, |line| {
        line.text()
            .get(..pos.offset)
            .map_or(0, UnicodeWidthStr::width)
    })
}

/// 画面の行の列 `column`（本文の左端から）の位置。
pub fn pos_at(lines: &[DisplayLine], row: usize, column: usize) -> Pos {
    Pos {
        row,
        offset: lines.get(row).map_or(0, |l| offset_at_column(l, column)),
    }
}

/// 表示行 `row` で、選択を始める既定の位置。ソースを持つ最初の単位（リストの記号等の後）。
pub fn first_content(lines: &[DisplayLine], row: usize) -> Pos {
    let offset = lines.get(row).map_or(0, |line| {
        units(line)
            .iter()
            .find(|u| u.source.is_some())
            .map_or(0, |u| u.text.start)
    });
    Pos { row, offset }
}

/// ソース位置 `source` を表示する位置。再レイアウトの後に選択を移し直すのに使う。
pub fn pos_of_source(lines: &[DisplayLine], row: usize, source: usize) -> Pos {
    let offset = lines.get(row).map_or(0, |line| {
        units(line)
            .iter()
            .find(|u| u.source.as_ref().is_some_and(|s| s.contains(&source)))
            .map_or(0, |u| u.text.start)
    });
    Pos { row, offset }
}

/// 位置 `pos` のソース位置。ソースを持たない単位なら、その表示行の先頭のソース位置。
pub fn source_of(lines: &[DisplayLine], pos: Pos) -> Option<usize> {
    let line = lines.get(pos.row)?;
    Some(
        units(line)
            .iter()
            .find(|u| u.text.start == pos.offset)
            .and_then(|u| u.source.as_ref())
            .map_or(line.source.start, |s| s.start),
    )
}

/// 表示行のうち、ソースを持つ単位の位置とソース範囲。単位にソースがない行（ブロックの
/// 画像の行等）は、行全体を一つの単位とし、行のソース範囲を使う。
fn sourced(line: &DisplayLine) -> Vec<(Range<usize>, Range<usize>)> {
    let units: Vec<_> = units(line)
        .into_iter()
        .filter_map(|u| Some((u.text, u.source?)))
        .collect();
    if units.is_empty() && !line.source.is_empty() {
        // 行のどの位置から選んでも入るよう、文字列の範囲は行全体より広く取る。
        return vec![(0..usize::MAX, line.source.clone())];
    }
    units
}

/// 選択に対応する元のMarkdown（仕様4.6節）。対応するソースがなければ `None`。
///
/// 選択の最初と最後の単位のソースの間を写す。強調・取消線・リンク・画像・コードスパンは、
/// 表示する内容を全部選んでいれば記号や参照先を含む要素全体を写す。一部だけなら記号を
/// 含めない。選択の最初が、ソースの行で最初に表示する単位なら行の先頭（リストや引用の
/// 記号、見出しの `#`）から写す。行単位では、最後がソースの行で最後に表示する単位なら
/// 行の末尾まで写す。
pub fn text(selection: &Selection, lines: &[DisplayLine], document: &Document) -> Option<String> {
    let source = document.source.as_str();
    let (start, end) = (selection.start(), selection.end());
    let char_mode = selection.mode == Mode::Char;
    // 単位が選択の最初の位置より前か、最後の位置より後か。
    let precedes = |row: usize, text: &Range<usize>| {
        row < start.row || (char_mode && row == start.row && text.end <= start.offset)
    };
    let follows = |row: usize, text: &Range<usize>| {
        row > end.row || (char_mode && row == end.row && text.start > end.offset)
    };
    let units = |row: usize| sourced(&lines[row]).into_iter().map(move |u| (row, u));
    let last_row = lines.len().checked_sub(1)?;
    let inside: Vec<_> = (start.row..=end.row.min(last_row))
        .flat_map(units)
        .filter(|(row, (text, _))| !precedes(*row, text) && !follows(*row, text))
        .map(|(_, (_, range))| range)
        .collect();
    // 前後の単位は、選択の外で表示の順に最も近いもの。
    let before = (0..=start.row.min(last_row))
        .rev()
        .find_map(|row| units(row).rfind(|(row, (text, _))| precedes(*row, text)))
        .map(|(_, (_, range))| range.end);
    let after = (end.row..lines.len())
        .find_map(|row| units(row).find(|(row, (text, _))| follows(*row, text)))
        .map(|(_, (_, range))| range.start);
    let mut from = inside.first()?.start.min(source.len());
    let mut to = inside.last()?.end.min(source.len()).max(from);
    whole_elements(&document.nodes, source, &mut from, &mut to);
    let begin = source[..from].rfind('\n').map_or(0, |i| i + 1);
    let finish = source[to..].find('\n').map_or(source.len(), |i| to + i);
    if before.is_none_or(|previous| previous <= begin) {
        from = begin;
    }
    if !char_mode && after.is_none_or(|next| next >= finish) {
        to = finish;
    }
    let text = clipboard::clean(&source[from..to.max(from)]);
    (!text.is_empty()).then_some(text)
}

/// 範囲 `from..to` が表示する内容を全部含む行内の要素を、要素全体へ広げる。内側の要素から
/// 先に広げ、外側の要素の判定に使う。
fn whole_elements(nodes: &[Node], source: &str, from: &mut usize, to: &mut usize) {
    for node in nodes {
        if node.source.end <= *from || node.source.start >= *to {
            continue;
        }
        whole_elements(&node.children, source, from, to);
        let content = match &node.kind {
            Kind::Element(
                Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Link { .. }
                | Tag::Image { .. },
            ) => match (node.children.first(), node.children.last()) {
                (Some(first), Some(last)) => first.source.start..last.source.end,
                _ => continue,
            },
            Kind::Code(_) => {
                let raw = &source[node.source.clone()];
                let inner = raw.trim_start_matches('`');
                let start = node.source.start + raw.len() - inner.len();
                start..start + inner.trim_end_matches('`').len()
            }
            _ => continue,
        };
        if *from <= content.start && *to >= content.end {
            *from = (*from).min(node.source.start);
            *to = (*to).max(node.source.end);
        }
    }
}
