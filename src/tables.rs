use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::markdown;

/// Выравнивание колонки из строки `| --- | :---: | ---: |`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColAlign {
    None,
    Left,
    Center,
    Right,
}

/// Ячейка в исходном тексте: байтовый диапазон и сырой фрагмент между `|`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCell {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Распознанная Markdown-таблица. Строка выравнивания в сетку не входит.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdTable {
    pub start: usize,
    pub end: usize,
    pub align_start: usize,
    pub align_end: usize,
    pub alignments: Vec<ColAlign>,
    pub header: Vec<TableCell>,
    pub rows: Vec<Vec<TableCell>>,
}

impl MdTable {
    pub fn column_count(&self) -> usize {
        self.header.len()
    }

    /// Строка 0 — заголовок, дальше строки данных.
    pub fn cell(&self, row: usize, col: usize) -> Option<&TableCell> {
        if row == 0 {
            self.header.get(col)
        } else {
            self.rows.get(row - 1)?.get(col)
        }
    }

    pub fn row_count(&self) -> usize {
        1 + self.rows.len()
    }
}

/// Разбор таблиц по исходному тексту (без переписывания вики-ссылок).
pub fn parse_tables(source: &str) -> Vec<MdTable> {
    let (body, base) = body_of(source);
    let mut tables: Vec<MdTable> = parse_grids(body)
        .into_iter()
        .map(|grid| grid.table)
        .collect();
    if base > 0 {
        for table in &mut tables {
            table.start += base;
            table.end += base;
            table.align_start += base;
            table.align_end += base;
            let rows = table.rows.iter_mut().flatten();
            for cell in table.header.iter_mut().chain(rows) {
                cell.start += base;
                cell.end += base;
            }
        }
    }
    tables
}

/// Текст без метки порядка байтов и шапки YAML и его смещение в файле.
fn body_of(source: &str) -> (&str, usize) {
    let (_, body) = markdown::split_frontmatter(source);
    (body, source.len() - body.len())
}

/// Таблица вместе с её строками в тексте. `lines[0]` — заголовок,
/// `lines[1]` — выравнивание, дальше строки данных.
struct Grid {
    table: MdTable,
    lines: Vec<Line>,
}

/// Строка таблицы: `bol` — начало строки файла, `start` — после префикса
/// (`> `, отступ списка), `text_end` — без пробелов в конце, `eol..end` —
/// перевод строки.
struct Line {
    bol: usize,
    start: usize,
    text_end: usize,
    eol: usize,
    end: usize,
    /// Строка начинается с `|`.
    lead: bool,
    /// Строка кончается на `|`.
    trail: bool,
    /// Есть хоть одна `|`. Абзац сразу под таблицей по GFM тоже строка
    /// таблицы, но `|` в нём нет.
    piped: bool,
    cells: Vec<TableCell>,
}

/// Границы таблицы и число колонок даёт pulldown-cmark, ячейки режутся
/// здесь: нужны их точные места в файле и ячейки сверх числа колонок.
fn parse_grids(source: &str) -> Vec<Grid> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    let mut grids = Vec::new();
    let mut quotes = 0usize;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote(_)) => quotes += 1,
            Event::End(TagEnd::BlockQuote(_)) => quotes -= 1,
            Event::Start(Tag::Table(alignments)) => {
                let alignments = alignments.iter().copied().map(map_align).collect();
                grids.extend(read_grid(source, range, quotes, alignments));
            }
            _ => {}
        }
    }
    grids
}

fn read_grid(
    source: &str,
    range: Range<usize>,
    quotes: usize,
    mut alignments: Vec<ColAlign>,
) -> Option<Grid> {
    let end = range.end.min(source.len());
    let mut lines = vec![read_line(
        source,
        line_begin(source, range.start),
        range.start,
    )];
    while let Some(last) = lines.last().filter(|line| line.end < end) {
        let bol = last.end;
        lines.push(read_line(source, bol, skip_quotes(source, bol, quotes)));
    }
    // Вторая строка всегда выравнивание: без неё это не таблица.
    let (header, align) = (lines.first()?, lines.get(1)?);
    let cols = header.cells.len();
    if cols == 0 {
        return None;
    }
    if alignments.len() < cols {
        alignments.resize(cols, ColAlign::None);
    }
    let table = MdTable {
        start: range.start,
        end,
        align_start: align.bol,
        align_end: align.end,
        alignments,
        header: header.cells.clone(),
        rows: lines[2..].iter().map(|line| line.cells.clone()).collect(),
    };
    Some(Grid { table, lines })
}

fn line_begin(source: &str, at: usize) -> usize {
    source[..at]
        .rfind(['\n', '\r'])
        .map_or(0, |index| index + 1)
}

/// Место после `>` всех цитат, в которых лежит таблица.
fn skip_quotes(source: &str, bol: usize, quotes: usize) -> usize {
    let bytes = source.as_bytes();
    let mut at = bol;
    for _ in 0..quotes {
        let mark = skip_blanks(bytes, at);
        if bytes.get(mark) != Some(&b'>') {
            break;
        }
        at = mark + 1;
    }
    at
}

fn skip_blanks(bytes: &[u8], mut at: usize) -> usize {
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    at
}

/// Ячейки строки таблицы по `|`. Экранированная `\|` ячейку не делит
/// (так в Obsidian пишут `[[заметка\|подпись]]`). Крайние `|` необязательны.
fn read_line(source: &str, bol: usize, from: usize) -> Line {
    let bytes = source.as_bytes();
    let eol = source[from..]
        .find(['\n', '\r'])
        .map_or(source.len(), |index| from + index);
    let end = match &bytes[eol..] {
        [b'\r', b'\n', ..] => eol + 2,
        [] => eol,
        _ => eol + 1,
    };
    let start = skip_blanks(bytes, from).min(eol);
    let text_end = start + source[start..eol].trim_end_matches([' ', '\t']).len();
    let lead = bytes[start..text_end].first() == Some(&b'|');
    let mut piped = lead;
    let mut cells = Vec::new();
    let mut cell_at = start + usize::from(lead);
    let cell = |start: usize, end: usize| TableCell {
        start,
        end,
        text: source[start..end].to_string(),
    };
    let first = cell_at;
    for at in first..text_end {
        // Как в GFM: `|` экранирует черта прямо перед ней, даже в `\\|`.
        if bytes[at] == b'|' && !(at > start && bytes[at - 1] == b'\\') {
            cells.push(cell(cell_at, at));
            cell_at = at + 1;
            piped = true;
        }
    }
    let trail = piped && cell_at == text_end;
    if cell_at < text_end {
        cells.push(cell(cell_at, text_end));
    }
    Line {
        bol,
        start,
        text_end,
        eol,
        end,
        lead,
        trail,
        piped,
        cells,
    }
}

/// Заменить текст ячейки (`row` 0 — заголовок). Один кусок в файле.
pub fn replace_cell(
    source: &str,
    table: usize,
    row: usize,
    col: usize,
    text: &str,
) -> Option<String> {
    let tables = parse_tables(source);
    let cell = tables.get(table)?.cell(row, col)?;
    let mut out = String::with_capacity(source.len() + text.len());
    out.push_str(&source[..cell.start]);
    out.push_str(text);
    out.push_str(&source[cell.end..]);
    Some(out)
}

/// Записать значение ячейки (`row` 0 — заголовок). Отступы вокруг текста
/// остаются прежними, `|` экранируется, короткая строка дополняется.
/// `None` — таблицы или ячейки нет либо значение то же самое.
pub fn set_cell(source: &str, table: usize, row: usize, col: usize, value: &str) -> Option<String> {
    let value = value.replace("\r\n", " ").replace(['\n', '\r'], " ");
    let value = escape_cell_pipes(value.trim());
    edit_table(source, table, |_, grid, edits| {
        let line = &grid.lines[if row == 0 { 0 } else { row.checked_add(1)? }..];
        let line = line.first()?;
        let Some(cell) = line.cells.get(col) else {
            if value.is_empty() || col >= grid.table.column_count() {
                return None;
            }
            let mut tail = String::from(if line.trail { "" } else { " |" });
            tail.push_str(&"  |".repeat(col - line.cells.len()));
            tail.push_str(&format!(" {value} |"));
            edits.push((line.text_end..line.text_end, tail));
            return Some(());
        };
        let old = cell.text.trim();
        if old == value {
            return None;
        }
        let (mut before, mut after) = if old.is_empty() {
            // Ширина пустой ячейки сохраняется: столбцы остаются ровными.
            let spare = cell.text.chars().count().saturating_sub(1);
            let spare = spare.saturating_sub(value.chars().count()).max(1);
            (" ".to_string(), " ".repeat(spare))
        } else {
            let left = cell.text.len() - cell.text.trim_start().len();
            let right = cell.text.trim_end().len();
            (
                cell.text[..left].to_string(),
                cell.text[right..].to_string(),
            )
        };
        // Без крайних `|` пустая ячейка пропала бы, а `# ` или `- ` в начале
        // строки оборвали бы таблицу.
        if col == 0 && !line.lead && !starts_line_safely(&value) {
            before = "| ".to_string();
        }
        if col + 1 == line.cells.len() && !line.trail {
            if value.is_empty() {
                after = " |".to_string();
            }
        } else if after.is_empty() && value.ends_with('\\') {
            after.push(' ');
        }
        edits.push((cell.start..cell.end, format!("{before}{value}{after}")));
        Some(())
    })
}

/// Добавить пустую строку данных в конец таблицы.
pub fn add_row(source: &str, table: usize) -> Option<String> {
    insert_row_at(source, table, usize::MAX)
}

/// `at` — индекс среди строк данных (0 сразу под заголовком).
pub fn insert_row_at(source: &str, table: usize, at: usize) -> Option<String> {
    edit_table(source, table, |text, grid, edits| {
        let (header, align) = (&grid.lines[0], &grid.lines[1]);
        let eol = &text[header.eol..header.end];
        // Префикс берётся у строки выравнивания: в строке заголовка может
        // стоять маркер пункта списка.
        let prefix = &text[align.bol..align.start];
        let row = format!("{prefix}|{}", "  |".repeat(grid.table.column_count()));
        let last = grid.lines.last()?;
        edits.push(match grid.lines[2..].get(at) {
            Some(line) => (line.bol..line.bol, row + eol),
            None if last.end > last.eol => (last.end..last.end, row + eol),
            None => (last.eol..last.eol, format!("{eol}{row}")),
        });
        Some(())
    })
}

/// `row` — индекс в сетке: 0 заголовок, дальше данные. Заголовок не удаляется.
pub fn delete_row_at(source: &str, table: usize, row: usize) -> Option<String> {
    if row == 0 {
        return None;
    }
    edit_table(source, table, |_, grid, edits| {
        let index = row.checked_add(1)?;
        let line = grid.lines.get(index)?;
        let gone = if line.end > line.eol {
            line.bol..line.end
        } else {
            // Последняя строка файла без перевода строки: он не появляется.
            grid.lines[index - 1].eol..line.eol
        };
        edits.push((gone, String::new()));
        Some(())
    })
}

/// Добавить колонку во все строки, включая строку выравнивания.
pub fn add_column(source: &str, table: usize) -> Option<String> {
    insert_column_at(source, table, usize::MAX)
}

/// Вставить пустую колонку в позиции `col` (текущая уезжает вправо).
/// Строка без `|` (абзац под таблицей) не меняется.
pub fn insert_column_at(source: &str, table: usize, col: usize) -> Option<String> {
    edit_table(source, table, |_, grid, edits| {
        let cols = grid.table.column_count();
        let col = col.min(cols);
        for (index, line) in grid.lines.iter().enumerate() {
            if !line.piped {
                continue;
            }
            let fill = if index == 1 { " --- |" } else { "  |" };
            match line.cells.get(col) {
                Some(_) if col == 0 && !line.lead => {
                    edits.push((line.start..line.start, format!("|{fill}")));
                }
                Some(cell) => edits.push((cell.start..cell.start, fill.to_string())),
                None if line.cells.len() == cols => {
                    let bar = if line.trail { "" } else { " |" };
                    edits.push((line.text_end..line.text_end, format!("{bar}{fill}")));
                }
                // Короткая строка: ячеек справа в ней и так нет.
                None => {}
            }
        }
        Some(())
    })
}

/// Удалить колонку. Строка без `|` (абзац под таблицей) не меняется.
pub fn delete_column_at(source: &str, table: usize, col: usize) -> Option<String> {
    edit_table(source, table, |text, grid, edits| {
        if grid.table.column_count() <= 1 || col >= grid.table.column_count() {
            return None;
        }
        for line in grid.lines.iter().filter(|line| line.piped) {
            let Some(cell) = line.cells.get(col) else {
                continue;
            };
            let whole = line.start..line.text_end;
            let rest = line.cells.len() - 1;
            if rest == 0 {
                edits.push((whole, "|  |".to_string()));
            } else if rest == 1 && !(line.lead && line.trail) {
                // Одна колонка без крайних `|` перестала бы быть таблицей.
                let kept = line.cells[1 - col].text.trim();
                edits.push((whole, format!("| {kept} |")));
            } else if col == 0 && !line.lead {
                let next = &line.cells[1];
                let text = next.text.trim_start();
                edits.push(if text.is_empty() {
                    (line.start..next.start, "|".to_string())
                } else {
                    let bar = if starts_line_safely(text) { "" } else { "| " };
                    (line.start..next.end - text.len(), bar.to_string())
                });
            } else if col == rest && !line.trail {
                let from = line.start + text[line.start..cell.start - 1].trim_end().len();
                edits.push((from..cell.end, String::new()));
            } else {
                edits.push((cell.start - 1..cell.end, String::new()));
            }
        }
        Some(())
    })
}

type Edits = Vec<(Range<usize>, String)>;

/// Применить правки к одной таблице. Всё, что в них не входит, остаётся
/// байт в байт: отступы, выравнивание столбцов, переводы строк.
fn edit_table(
    source: &str,
    table: usize,
    plan: impl FnOnce(&str, &Grid, &mut Edits) -> Option<()>,
) -> Option<String> {
    let (body, base) = body_of(source);
    let grids = parse_grids(body);
    let mut edits = Edits::new();
    plan(body, grids.get(table)?, &mut edits)?;
    let extra: usize = edits.iter().map(|(_, text)| text.len()).sum();
    let mut out = String::with_capacity(source.len() + extra);
    out.push_str(&source[..base]);
    let mut at = 0;
    for (range, text) in edits {
        out.push_str(&body[at..range.start]);
        out.push_str(&text);
        at = range.end;
    }
    out.push_str(&body[at..]);
    Some(out)
}

/// Можно ли начать таким текстом строку без `|`: он не примется за пункт
/// списка, заголовок, цитату и не будет пустым.
fn starts_line_safely(text: &str) -> bool {
    let after = text.trim_start_matches(|ch: char| ch.is_ascii_digit());
    text.starts_with(char::is_alphanumeric) && !after.starts_with(['.', ')'])
}

/// Экранировать `|`, набранную в ячейке, чтобы она не делила ячейку.
/// Уже экранированные `\|` не трогаем.
pub fn escape_cell_pipes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut backslashes = 0usize;
    for ch in text.chars() {
        if ch == '|' && backslashes.is_multiple_of(2) {
            out.push('\\');
        }
        backslashes = if ch == '\\' { backslashes + 1 } else { 0 };
        out.push(ch);
    }
    out
}

fn map_align(value: pulldown_cmark::Alignment) -> ColAlign {
    match value {
        pulldown_cmark::Alignment::None => ColAlign::None,
        pulldown_cmark::Alignment::Left => ColAlign::Left,
        pulldown_cmark::Alignment::Center => ColAlign::Center,
        pulldown_cmark::Alignment::Right => ColAlign::Right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_without_outer_pipes_keep_all_columns() {
        let src = "a | b\n--|--\n1 | 2\n";
        let table = &parse_tables(src)[0];
        assert_eq!(table.column_count(), 2);
        assert_eq!(table.cell(1, 1).unwrap().text.trim(), "2");
        let grown = add_row(src, 0).unwrap();
        assert!(
            grown.contains("| 1 | 2|") || grown.contains("1 | 2"),
            "{grown}"
        );
        let again = &parse_tables(&grown)[0];
        assert_eq!(again.column_count(), 2);
        assert_eq!(again.cell(1, 1).unwrap().text.trim(), "2");
    }

    #[test]
    fn escaped_pipe_stays_inside_cell() {
        let src = "| ссылка | x |\n| --- | --- |\n| [[заметка\\|подпись]] | 2 |\n";
        let table = &parse_tables(src)[0];
        assert_eq!(table.column_count(), 2);
        assert_eq!(
            table.cell(1, 0).unwrap().text.trim(),
            "[[заметка\\|подпись]]"
        );
        assert_eq!(table.cell(1, 1).unwrap().text.trim(), "2");
        let wide = insert_column_at(src, 0, 2).unwrap();
        assert!(wide.contains("[[заметка\\|подпись]]"), "{wide}");
        assert!(wide.contains("| 2 |"), "{wide}");
    }

    #[test]
    fn short_alignment_line_is_recognised() {
        let src = "| a | b |\n|-|-|\n| 1 | 2 |\n";
        let table = &parse_tables(src)[0];
        assert_eq!(table.row_count(), 2);
        let out = replace_cell(src, 0, 1, 0, " X ").unwrap();
        assert!(out.contains("|-|-|"), "{out}");
        assert!(out.contains("| X | 2 |"), "{out}");
    }

    #[test]
    fn extra_cells_are_not_dropped() {
        let src = "| a | b |\n| --- | --- |\n| 1 | 2 | лишнее |\n";
        let out = add_row(src, 0).unwrap();
        assert!(out.contains("лишнее"), "{out}");
    }

    #[test]
    fn typed_pipe_is_escaped_once() {
        assert_eq!(escape_cell_pipes("a|b"), "a\\|b");
        assert_eq!(escape_cell_pipes("a\\|b"), "a\\|b");
        assert_eq!(escape_cell_pipes("a\\\\|b"), "a\\\\\\|b");
    }

    fn sample() -> &'static str {
        "| Name | Qty |\n| --- | ---: |\n| apples | 3 |\n| **tea** | 1 |\n"
    }

    #[test]
    fn parse_reads_bounds_cells_and_alignment() {
        let tables = parse_tables(sample());
        assert_eq!(tables.len(), 1);
        let table = &tables[0];
        assert_eq!(table.start, 0);
        assert_eq!(&sample()[table.start..table.end], sample());
        assert_eq!(table.column_count(), 2);
        assert_eq!(table.header[0].text.trim(), "Name");
        assert_eq!(table.header[1].text.trim(), "Qty");
        assert_eq!(table.alignments, vec![ColAlign::None, ColAlign::Right]);
        assert!(sample()[table.align_start..table.align_end].contains("---"));
        assert!(!sample()[table.align_start..table.align_end].contains("apples"));
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][0].text.trim(), "apples");
        assert_eq!(table.rows[1][0].text.trim(), "**tea**");
        assert_eq!(
            sample()[table.rows[1][0].start..table.rows[1][0].end].trim(),
            "**tea**"
        );
    }

    #[test]
    fn incomplete_pipe_line_stays_text() {
        let source = "Not a table\n| bad |\n";
        assert!(parse_tables(source).is_empty());
    }

    #[test]
    fn extra_header_pipes_keep_all_columns() {
        let source = "| № | Роль | Фон | Паттерн |\n| --- | --- | --- | --- |\n| 1 | a | b | c |\n";
        let tables = parse_tables(source);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].column_count(), 4);
        assert_eq!(tables[0].header[3].text.trim(), "Паттерн");
        assert_eq!(tables[0].rows[0][3].text.trim(), "c");
        assert_eq!(&source[tables[0].start..tables[0].end], source);
    }

    #[test]
    fn replace_cell_rewrites_only_that_span() {
        let source = sample();
        let next = replace_cell(source, 0, 1, 0, " pears ").unwrap();
        assert!(next.contains("| pears | 3 |"));
        assert!(next.contains("| **tea** | 1 |"));
        assert!(next.contains("| Name | Qty |"));
        assert!(!next.contains("apples"));
        let tables = parse_tables(&next);
        assert_eq!(tables[0].rows[0][0].text.trim(), "pears");
    }

    #[test]
    fn replace_header_cell() {
        let next = replace_cell(sample(), 0, 0, 1, " Count ").unwrap();
        assert!(next.starts_with("| Name | Count |\n"));
    }

    #[test]
    fn add_row_appends_empty_data_line() {
        let next = add_row(sample(), 0).unwrap();
        let tables = parse_tables(&next);
        assert_eq!(tables[0].rows.len(), 3);
        assert_eq!(tables[0].rows[2][0].text.trim(), "");
        assert_eq!(tables[0].rows[2][1].text.trim(), "");
        assert!(next.ends_with("|  |  |\n") || next.contains("|  |  |\n"));
    }

    #[test]
    fn add_column_extends_header_align_and_body() {
        let next = add_column(sample(), 0).unwrap();
        let tables = parse_tables(&next);
        assert_eq!(tables[0].column_count(), 3);
        assert_eq!(tables[0].header.len(), 3);
        assert_eq!(tables[0].rows[0].len(), 3);
        let align = &next[tables[0].align_start..tables[0].align_end];
        assert!(align.matches("---").count() >= 3);
    }

    #[test]
    fn insert_row_and_column_around_cell() {
        let source = sample();
        let above = insert_row_at(source, 0, 0).unwrap();
        let tables = parse_tables(&above);
        assert_eq!(tables[0].rows.len(), 3);
        assert_eq!(tables[0].rows[0][0].text.trim(), "");
        assert_eq!(tables[0].rows[1][0].text.trim(), "apples");
        let left = insert_column_at(source, 0, 0).unwrap();
        let tables = parse_tables(&left);
        assert_eq!(tables[0].column_count(), 3);
        assert_eq!(tables[0].header[1].text.trim(), "Name");
        let right = insert_column_at(source, 0, 1).unwrap();
        let tables = parse_tables(&right);
        assert_eq!(tables[0].header[1].text.trim(), "");
        assert_eq!(tables[0].header[2].text.trim(), "Qty");
    }

    #[test]
    fn delete_row_and_column_keep_header() {
        let source = sample();
        assert!(delete_row_at(source, 0, 0).is_none());
        let gone = delete_row_at(source, 0, 1).unwrap();
        let tables = parse_tables(&gone);
        assert_eq!(tables[0].rows.len(), 1);
        assert_eq!(tables[0].rows[0][0].text.trim(), "**tea**");
        let one_col = delete_column_at(source, 0, 1).unwrap();
        let tables = parse_tables(&one_col);
        assert_eq!(tables[0].column_count(), 1);
        assert!(delete_column_at(&one_col, 0, 0).is_none());
    }

    #[test]
    fn positions_survive_wikilink_like_text() {
        let source = "| [[note]] | x |\n| --- | --- |\n| a | b |\n";
        let tables = parse_tables(source);
        let cell = &tables[0].header[0];
        assert_eq!(source[cell.start..cell.end].trim(), "[[note]]");
        let next = replace_cell(source, 0, 0, 0, " [[other]] ").unwrap();
        assert!(next.contains("[[other]]"));
        assert!(!next.contains("[[note]]"));
    }

    #[test]
    fn dash_row_and_paragraph_below_survive_edits() {
        let src =
            "| a | b |\n|---|---|\n| - | - |\n| 1 | 2 |\nАбзац сразу под таблицей\n\nдальше\n";
        let table = &parse_tables(src)[0];
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.cell(1, 0).unwrap().text, " - ");
        assert_eq!(table.cell(3, 0).unwrap().text, "Абзац сразу под таблицей");
        assert_eq!(
            insert_row_at(src, 0, 1).unwrap(),
            "| a | b |\n|---|---|\n| - | - |\n|  |  |\n| 1 | 2 |\nАбзац сразу под таблицей\n\nдальше\n"
        );
        assert_eq!(
            delete_row_at(src, 0, 2).unwrap(),
            "| a | b |\n|---|---|\n| - | - |\nАбзац сразу под таблицей\n\nдальше\n"
        );
        assert_eq!(
            insert_column_at(src, 0, 1).unwrap(),
            "| a |  | b |\n|---| --- |---|\n| - |  | - |\n| 1 |  | 2 |\nАбзац сразу под таблицей\n\nдальше\n"
        );
        assert_eq!(
            delete_column_at(src, 0, 0).unwrap(),
            "| b |\n|---|\n| - |\n| 2 |\nАбзац сразу под таблицей\n\nдальше\n"
        );
    }

    #[test]
    fn edits_keep_other_bytes() {
        let src =
            "до\n\n| имя     |  кол |\n|:--------|-----:|\n| яблоки  |    3 |  \n| чай|1|\n\nпосле";
        assert_eq!(
            add_row(src, 0).unwrap(),
            "до\n\n| имя     |  кол |\n|:--------|-----:|\n| яблоки  |    3 |  \n| чай|1|\n|  |  |\n\nпосле"
        );
        assert_eq!(
            add_column(src, 0).unwrap(),
            "до\n\n| имя     |  кол |  |\n|:--------|-----:| --- |\n| яблоки  |    3 |  |  \n| чай|1|  |\n\nпосле"
        );
        assert_eq!(
            delete_column_at(src, 0, 1).unwrap(),
            "до\n\n| имя     |\n|:--------|\n| яблоки  |  \n| чай|\n\nпосле"
        );
    }

    #[test]
    fn quote_list_crlf_and_bom() {
        let quote = "> |a|b|\n>|---|---|\n> |1|2|\n\nтекст\n";
        let table = &parse_tables(quote)[0];
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.cell(1, 1).unwrap().text, "2");
        assert_eq!(
            insert_row_at(quote, 0, 1).unwrap(),
            "> |a|b|\n>|---|---|\n> |1|2|\n>|  |  |\n\nтекст\n"
        );
        assert_eq!(
            delete_column_at(quote, 0, 0).unwrap(),
            "> |b|\n>|---|\n> |2|\n\nтекст\n"
        );

        let list = "- пункт\n\n  > | a | b |\n  > |---|---|\n  > | 1 | 2 |\n\n- | x | y |\n  |---|---|\n  | 3 | 4 |\n";
        assert_eq!(parse_tables(list).len(), 2);
        assert_eq!(
            insert_row_at(list, 0, 0).unwrap(),
            list.replace("  > | 1", "  > |  |  |\n  > | 1")
        );
        assert_eq!(
            insert_row_at(list, 1, 0).unwrap(),
            list.replace("  | 3", "  |  |  |\n  | 3")
        );
        assert_eq!(
            delete_row_at(list, 1, 1).unwrap(),
            list.replace("  | 3 | 4 |\n", "")
        );

        let crlf = "| a | b |\r\n|---|---|\r\n| 1 | 2 |\r\nконец\r\n\r\n";
        assert_eq!(
            insert_row_at(crlf, 0, 0).unwrap(),
            "| a | b |\r\n|---|---|\r\n|  |  |\r\n| 1 | 2 |\r\nконец\r\n\r\n"
        );
        assert_eq!(
            insert_column_at(crlf, 0, 0).unwrap(),
            "|  | a | b |\r\n| --- |---|---|\r\n|  | 1 | 2 |\r\nконец\r\n\r\n"
        );

        let bom = "\u{feff}| a | b |\n|---|---|\n| 1 | 2 |";
        let table = &parse_tables(bom)[0];
        assert_eq!(table.cell(0, 0).unwrap().text, " a ");
        assert_eq!(&bom[table.header[0].start..table.header[0].end], " a ");
        // В файле без перевода строки в конце его не появляется.
        assert_eq!(add_row(bom, 0).unwrap(), format!("{bom}\n|  |  |"));
        assert_eq!(
            delete_row_at(bom, 0, 1).unwrap(),
            "\u{feff}| a | b |\n|---|---|"
        );
    }

    #[test]
    fn tables_without_outer_pipes_stay_tables() {
        let src = "a | b\n--|--\n1 | 2\n";
        for (next, want) in [
            (
                insert_column_at(src, 0, 0),
                [["", "a", "b"], ["", "1", "2"]],
            ),
            (
                insert_column_at(src, 0, 1),
                [["a", "", "b"], ["1", "", "2"]],
            ),
            (
                insert_column_at(src, 0, 2),
                [["a", "b", ""], ["1", "2", ""]],
            ),
        ] {
            let next = next.unwrap();
            let table = &parse_tables(&next)[0];
            for (row, cells) in want.iter().enumerate() {
                for (col, text) in cells.iter().enumerate() {
                    let cell = table.cell(row, col).unwrap_or_else(|| panic!("{next}"));
                    assert_eq!(cell.text.trim(), *text, "{next}");
                }
            }
        }
        for (col, head, body) in [(0, "b", "2"), (1, "a", "1")] {
            let next = delete_column_at(src, 0, col).unwrap();
            let table = &parse_tables(&next)[0];
            assert_eq!(table.column_count(), 1, "{next}");
            assert_eq!(table.cell(0, 0).unwrap().text.trim(), head);
            assert_eq!(table.cell(1, 0).unwrap().text.trim(), body);
        }
    }

    #[test]
    fn set_cell_keeps_padding_and_reports_no_change() {
        let src = "| имя     |  кол |\n|---------|-----:|\n| яблоки  |    3 |\n|x|\n||а|\n";
        assert_eq!(set_cell(src, 0, 1, 0, "яблоки"), None);
        assert_eq!(set_cell(src, 0, 1, 1, " 3 "), None);
        assert_eq!(set_cell(src, 0, 2, 1, "  "), None);
        assert_eq!(set_cell(src, 0, 4, 0, "а"), None);
        assert_eq!(set_cell(src, 0, 1, 2, "а"), None);
        assert_eq!(set_cell(src, 1, 0, 0, "а"), None);
        assert_eq!(set_cell(src, 0, usize::MAX, 0, "а"), None);
        let swap = |from: &str, to: &str| Some(src.replacen(from, to, 1));
        assert_eq!(
            set_cell(src, 0, 1, 0, "груши"),
            swap("| яблоки  |", "| груши  |")
        );
        assert_eq!(set_cell(src, 0, 0, 1, "шт"), swap("  кол |", "  шт |"));
        assert_eq!(set_cell(src, 0, 1, 1, ""), swap("|    3 |", "|     |"));
        assert_eq!(set_cell(src, 0, 2, 1, "y"), swap("|x|", "|x| y |"));
        assert_eq!(
            set_cell(src, 0, 3, 0, "a|b\nc"),
            swap("||а|", "| a\\|b c |а|")
        );
        assert_eq!(set_cell(src, 0, 2, 0, "\\"), swap("|x|", "|\\ |"));
    }

    #[test]
    fn set_cell_fills_padded_blank_and_open_rows() {
        let src = "| a      | b |\n|--------|---|\n|        |   |\n";
        assert_eq!(
            set_cell(src, 0, 1, 0, "чай").unwrap(),
            "| a      | b |\n|--------|---|\n| чай    |   |\n"
        );
        let open = "> a | b | c\n> --|---|--\n> 1 | 2 | 3\n> низ\n";
        let get = |row: usize, col: usize, value: &str| {
            let next = set_cell(open, 0, row, col, value).unwrap();
            let table = &parse_tables(&next)[0];
            assert_eq!(table.rows.len(), 2, "{next}");
            assert_eq!(table.column_count(), 3, "{next}");
            assert_eq!(table.cell(row, col).unwrap().text.trim(), value, "{next}");
            next
        };
        assert_eq!(get(1, 0, "7"), open.replace("> 1 |", "> 7 |"));
        assert_eq!(get(2, 0, "верх"), open.replace("низ", "верх"));
        assert_eq!(get(2, 2, "x"), open.replace("низ", "низ |  | x |"));
        for value in ["", "# x", "- x", "1. x", "> x", "---"] {
            for row in [0, 1, 2] {
                get(row, 0, value);
            }
        }
        for col in [1, 2] {
            get(0, col, "");
            get(1, col, "");
        }
    }

    /// Перебор мелких таблиц: сетка совпадает с разбором pulldown-cmark,
    /// а правки меняют ровно то, что просили.
    #[test]
    fn edits_agree_with_the_parser_on_many_tables() {
        let heads = ["| a | b |", "a | b", "a|b |", "|a|b"];
        let rows = [
            "| 1 | 2 |",
            "3 | 4",
            "|5|",
            "||6|",
            "| 7 | 8 | 9 |",
            "низ",
            "x \\| y | z",
            "|a\\\\|b|c|",
            "| - | - |",
            "|  |",
            "10 |  | 11",
            "`a|b` | c",
        ];
        let texts = |source: &str| -> Vec<Vec<String>> {
            let table = &parse_tables(source)[0];
            (0..table.row_count())
                .map(|row| {
                    (0..table.column_count())
                        .map(|col| {
                            let cell = table.cell(row, col);
                            cell.map_or(String::new(), |cell| cell.text.trim().to_string())
                        })
                        .collect()
                })
                .collect()
        };
        for head in heads {
            for first in rows {
                for second in rows {
                    for (prefix, eol) in [("", "\n"), ("> ", "\n"), ("", "\r\n")] {
                        let source = [head, "-|:-:", first, second, "", "конец"]
                            .map(|line| format!("{prefix}{line}"))
                            .join(eol);
                        let grid = texts(&source);
                        assert_eq!(grid.len(), 3, "{source}");
                        let events = Parser::new_ext(&source, Options::ENABLE_TABLES);
                        let count = events
                            .filter(|event| matches!(event, Event::Start(Tag::TableRow)))
                            .count();
                        assert_eq!(count, 2, "{source}");
                        for at in 0..=2 {
                            let next = insert_row_at(&source, 0, at).unwrap();
                            let mut want = grid.clone();
                            want.insert(at + 1, vec![String::new(); 2]);
                            assert_eq!(texts(&next), want, "{next}");
                            let back = delete_row_at(&next, 0, at + 1);
                            assert_eq!(back.as_deref(), Some(source.as_str()));
                        }
                        for col in 0..2 {
                            let next = insert_column_at(&source, 0, col).unwrap();
                            let mut want = grid.clone();
                            for (row, cells) in want.iter_mut().enumerate() {
                                if row > 0 && [first, second][row - 1] == "низ" {
                                    cells.push(String::new());
                                } else {
                                    cells.insert(col, String::new());
                                }
                            }
                            assert_eq!(texts(&next), want, "{source}\n->\n{next}");
                            let next = delete_column_at(&source, 0, col).unwrap();
                            for (row, cells) in texts(&next).iter().enumerate() {
                                let text = if row > 0 && [first, second][row - 1] == "низ" {
                                    "низ"
                                } else {
                                    grid[row][1 - col].as_str()
                                };
                                assert_eq!(cells[0], text, "{source}\n->\n{next}");
                            }
                            for row in 0..3 {
                                for value in ["", "- я", "слово"] {
                                    let mut want = grid.clone();
                                    want[row][col] = value.to_string();
                                    match set_cell(&source, 0, row, col, value) {
                                        Some(next) => assert_eq!(texts(&next), want, "{next}"),
                                        None => assert_eq!(grid, want, "{source}"),
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
