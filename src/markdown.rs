use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use pulldown_cmark::{html, CowStr, Event, LinkType, OffsetIter, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Markdown,
    Wiki,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLink {
    pub kind: LinkKind,
    pub target: String,
    pub line: usize,
}

/// Без метки порядка байтов (U+FEFF) в начале. Её оставляют редакторы
/// Windows; с ней первая строка `# Заголовок` или `---` не узнаётся.
/// Сам файл не меняется: метка снимается только при разборе.
pub fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Разметка, которую понимают и предпросмотр, и редактор, и индекс ссылок.
/// Шапка YAML сюда не входит: её отделяет `split_frontmatter`.
pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

/// Заголовки заметки — те же, что показывает предпросмотр. Текст берётся как
/// написан, с разметкой внутри, но без знаков самого заголовка.
pub fn headings(source: &str) -> Vec<Heading> {
    let (front, body) = split_frontmatter(source);
    let mut lines = LineCount::new(body, front);
    let mut out = Vec::new();
    // Начало, уровень и границы содержимого открытого заголовка.
    let mut open: Option<(usize, u8, Option<Range<usize>>)> = None;
    for (event, range) in Parser::new_ext(body, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                open = Some((range.start, level as u8, None));
            }
            Event::End(TagEnd::Heading(_)) => {
                let Some((start, level, Some(inner))) = open.take() else {
                    continue;
                };
                // Подчёркнутый заголовок может занимать несколько строк.
                let text: Vec<&str> = body[inner].split_whitespace().collect();
                if !text.is_empty() {
                    out.push(Heading {
                        level,
                        text: text.join(" "),
                        line: lines.at(start),
                    });
                }
            }
            Event::End(_) => {}
            _ => {
                if let Some((_, _, inner)) = &mut open {
                    *inner = Some(match inner.take() {
                        Some(seen) => seen.start..seen.end.max(range.end),
                        None => range,
                    });
                }
            }
        }
    }
    out
}

/// Номера строк для смещений, которые идут по возрастанию.
struct LineCount<'a> {
    body: &'a str,
    at: usize,
    line: usize,
}

impl<'a> LineCount<'a> {
    /// `front` — шапка перед `body`: её строки входят в счёт.
    fn new(body: &'a str, front: Option<&str>) -> Self {
        Self {
            body,
            at: 0,
            line: front.map_or(0, count_newlines),
        }
    }

    fn at(&mut self, offset: usize) -> usize {
        self.line += count_newlines(&self.body[self.at..offset]);
        self.at = offset;
        self.line
    }
}

fn count_newlines(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

pub fn extract_links(source: &str) -> Vec<RawLink> {
    extract_links_and_tags(source).0
}

/// Ссылки и теги заметки за один разбор: индексу нужны и те и другие.
pub(crate) fn extract_links_and_tags(source: &str) -> (Vec<RawLink>, Vec<String>) {
    let (front, body) = split_frontmatter(source);
    let mut links = Vec::new();
    let mut tags = Vec::new();
    if let Some(front) = front {
        collect_frontmatter_tags(front, &mut tags);
        // Вики-ссылки в свойствах заметки (`related: "[[Другая]]"`).
        for (line, text) in front.lines().enumerate() {
            let mut at = 0;
            while let Some(found) = text[at..].find("[[") {
                let Some(link) = wiki_at(text, at + found) else {
                    at += found + 1;
                    continue;
                };
                at = link.end;
                push_wiki(&mut links, link.parts.target, line);
            }
        }
    }
    let parsed = parse_body(body);
    let mut markdown = parsed.links.into_iter().peekable();
    let mut lines = LineCount::new(body, front);
    let push_markdown = |links: &mut Vec<RawLink>, line: usize, target: String| {
        if is_local_markdown_target(&target) {
            links.push(RawLink {
                kind: LinkKind::Markdown,
                target,
                line,
            });
        }
    };
    for (range, token) in Tokens::new(body, parsed.literal) {
        let target = match token {
            Token::Tag(tag) => {
                push_tag(&mut tags, tag);
                continue;
            }
            Token::Wiki(parts) => parts.target,
        };
        // Ссылки идут в порядке текста, обычные и вики вперемежку.
        while let Some((start, target)) = markdown.next_if(|(start, _)| *start < range.start) {
            push_markdown(&mut links, lines.at(start), target);
        }
        // `[[имя]]` при определении `[имя]: …` — всё равно вики-ссылка.
        while markdown.next_if(|(start, _)| *start < range.end).is_some() {}
        push_wiki(&mut links, target, lines.at(range.start));
    }
    for (start, target) in markdown {
        push_markdown(&mut links, lines.at(start), target);
    }
    (links, tags)
}

/// `[[#Раздел]]` ведёт в тот же файл: в графе это не ребро.
fn push_wiki(links: &mut Vec<RawLink>, target: &str, line: usize) {
    if !target.is_empty() {
        links.push(RawLink {
            kind: LinkKind::Wiki,
            target: target.to_string(),
            line,
        });
    }
}

/// Части вики-ссылки `[[цель#раздел|подпись]]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WikiParts<'a> {
    /// Всё до `|`: цель вместе с разделом, как написано.
    pub link: &'a str,
    /// Имя заметки или путь. Пусто у `[[#Раздел]]`: это ссылка на текущий файл.
    pub target: &'a str,
    /// Раздел после `#`: заголовок или `^блок`.
    pub fragment: Option<&'a str>,
    /// Подпись после `|`.
    pub alias: Option<&'a str>,
}

/// Вики-ссылка в тексте: смещения в байтах.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WikiLink<'a> {
    /// Начало `[[`.
    pub start: usize,
    /// Байт после `]]`.
    pub end: usize,
    /// Начало видимой части: подписи, если она есть, иначе цели.
    pub shown: usize,
    pub parts: WikiParts<'a>,
}

/// Разбор внутренней части `цель#раздел|подпись` по правилам Obsidian.
/// Общий для предпросмотра, индекса ссылок и разметки редактора.
/// `None`, если в цели есть скобки или нет ни имени, ни раздела.
pub fn wiki_parts(inner: &str) -> Option<WikiParts<'_>> {
    let (link, alias) = match inner.split_once('|') {
        Some((link, alias)) => (link, Some(alias.trim()).filter(|alias| !alias.is_empty())),
        None => (inner, None),
    };
    if link.contains(['[', ']', '\n']) {
        return None;
    }
    // В таблицах Obsidian пишет `[[цель\|подпись]]`: обратная косая черта
    // экранирует `|` для таблицы и к имени не относится.
    let link = link.trim().trim_end_matches('\\').trim_end();
    let (target, fragment) = match link.split_once('#') {
        Some((target, fragment)) => (
            target.trim(),
            Some(fragment.trim()).filter(|fragment| !fragment.is_empty()),
        ),
        None => (link, None),
    };
    if target.is_empty() && fragment.is_none() {
        return None;
    }
    Some(WikiParts {
        link,
        target,
        fragment,
        alias,
    })
}

/// Вики-ссылка, которая начинается ровно с `[[` в `text[start..]`.
/// Ссылка кончается первой `]]` на той же строке; `[` внутри не бывает,
/// так что `[[a[b]]` — не ссылка ни в одном из разборов.
pub fn wiki_at(text: &str, start: usize) -> Option<WikiLink<'_>> {
    let rest = text.get(start..)?;
    if !rest.starts_with("[[") {
        return None;
    }
    // Дальше первой `[` или конца строки не смотрим: иначе строка из одних
    // `[[` без `]]` просматривалась бы до конца на каждой скобке.
    let bytes = rest.as_bytes();
    let mut close = 2;
    loop {
        match bytes.get(close)? {
            b'[' | b'\n' => return None,
            b']' if bytes.get(close + 1) == Some(&b']') => break,
            _ => close += 1,
        }
    }
    let inner = &rest[2..close];
    let parts = wiki_parts(inner)?;
    let shown = match inner.find('|') {
        Some(bar) if parts.alias.is_some() => start + 2 + bar + 1,
        _ => start + 2,
    };
    Some(WikiLink {
        start,
        end: start + close + 2,
        shown,
        parts,
    })
}

fn is_local_markdown_target(target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() || target.starts_with('#') {
        return false;
    }
    let path = target.split(['#', '?']).next().unwrap_or(target).trim();
    if path.is_empty() {
        return false;
    }
    if let Some((scheme, _)) = path.split_once(':') {
        if scheme.chars().all(|c| c.is_ascii_alphabetic()) && !scheme.is_empty() {
            return false;
        }
    }
    true
}

pub fn normalize(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Файл, на который ведёт ссылка Markdown: `%20` и прочие коды раскрыты,
/// раздел отброшен. Есть ли такой файл, не проверяется.
pub fn resolve_markdown(from: &Path, raw: &str) -> Option<PathBuf> {
    if !is_local_markdown_target(raw) {
        return None;
    }
    let (path, _) = split_target(raw);
    let path = decode_path(path).unwrap_or_else(|| path.to_string());
    let base = from.parent().unwrap_or(Path::new(""));
    Some(normalize(base.join(path)))
}

pub fn resolve_wiki(name: &str, pin: &Path, files: &[PathBuf]) -> Vec<PathBuf> {
    WikiLookup::new(files).resolve(name, pin)
}

/// Поиск файлов по имени из вики-ссылки. Строится один раз на проход
/// (предпросмотр, индекс), а не перебирает все файлы на каждую ссылку.
/// Имя сравнивается без учёта регистра, как в Obsidian.
pub struct WikiLookup<'a> {
    files: &'a [PathBuf],
    by_stem: OnceCell<HashMap<String, Vec<usize>>>,
    by_name: OnceCell<HashMap<String, Vec<usize>>>,
    by_path: OnceCell<HashMap<String, Vec<usize>>>,
}

impl<'a> WikiLookup<'a> {
    pub fn new(files: &'a [PathBuf]) -> Self {
        Self {
            files,
            by_stem: OnceCell::new(),
            by_name: OnceCell::new(),
            by_path: OnceCell::new(),
        }
    }

    /// `name` — цель ссылки; раздел и подпись отбрасываются.
    pub fn resolve(&self, name: &str, pin: &Path) -> Vec<PathBuf> {
        let Some(parts) = wiki_parts(name) else {
            return Vec::new();
        };
        let target = parts.target;
        if target.is_empty() {
            return Vec::new();
        }
        let (map, key) = if target.contains('/') {
            let mut relative = PathBuf::from(target);
            if relative.extension().is_none() {
                relative.set_extension("md");
            }
            let candidate = normalize(pin.join(relative));
            let map = self.by_path.get_or_init(|| {
                self.group(|path| {
                    Some(normalize(path.to_path_buf()).to_string_lossy().into_owned())
                })
            });
            (map, candidate.to_string_lossy().to_lowercase())
        } else if has_markdown_ext(Path::new(target)) {
            let map = self.by_name.get_or_init(|| {
                self.group(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_string)
                })
            });
            (map, target.to_lowercase())
        } else {
            let map = self.by_stem.get_or_init(|| {
                self.group(|path| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_string)
                })
            });
            (map, target.to_lowercase())
        };
        map.get(&key)
            .map(|found| found.iter().map(|at| self.files[*at].clone()).collect())
            .unwrap_or_default()
    }

    fn group(&self, key: impl Fn(&Path) -> Option<String>) -> HashMap<String, Vec<usize>> {
        let mut map: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, path) in self.files.iter().enumerate() {
            if let Some(key) = key(path) {
                map.entry(key.to_lowercase()).or_default().push(at);
            }
        }
        map
    }
}

/// `.md` или `.markdown` в любом регистре.
pub fn has_markdown_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

pub enum LocalLink {
    Open { path: PathBuf, line: Option<usize> },
    Missing { label: String },
    Pick { name: String },
    Tag { name: String },
}

pub fn render_html(
    source: &str,
    from: &Path,
    pin: Option<&Path>,
    files: &[PathBuf],
    href: &impl Fn(LocalLink) -> String,
    missing_prefix: &str,
) -> String {
    let source = strip_bom(source);
    let rewriter = Rewriter {
        from,
        source,
        sections: OnceCell::new(),
        pin,
        lookup: WikiLookup::new(files),
        href,
    };
    // Шапка YAML — метаданные: в HTML она не выводится, как в Obsidian.
    // Отделяем её сами: pulldown-cmark с ENABLE_YAML_STYLE_METADATA_BLOCKS
    // прятал бы и текст между двумя `---` в середине заметки.
    let (front, body) = split_frontmatter(source);
    let first_line = front.map_or(0, count_newlines);
    let rewritten = rewriter.rewrite(body);
    // Номер строки события — двоичным поиском по началам строк. Подсчёт `\n`
    // с начала файла на каждое событие был квадратичным: 200 мс на 200 КБ.
    let newlines: Vec<usize> = rewritten
        .bytes()
        .enumerate()
        .filter(|(_, byte)| *byte == b'\n')
        .map(|(index, _)| index)
        .collect();
    let mut events = Vec::new();
    let mut anchors = Anchors { last: None };
    let mut in_code = false;
    let mut in_html = false;
    let mut images = 0usize;
    for (event, range) in Parser::new_ext(&rewritten, options()).into_offset_iter() {
        let event = rewriter.link_event(event);
        let line = first_line + newlines.partition_point(|at| *at < range.start);
        match &event {
            // У конца блока номер его начала: такой якорь был бы повтором.
            Event::End(tag) => {
                match tag {
                    TagEnd::CodeBlock => in_code = false,
                    TagEnd::HtmlBlock => in_html = false,
                    TagEnd::Image => images = images.saturating_sub(1),
                    _ => {}
                }
                events.push(event);
                continue;
            }
            // Между `<tr>` и `<td>` якорю не место: разбор HTML вынес бы его
            // перед таблицей. Он встаёт в первую ячейку строки.
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                events.push(event);
                continue;
            }
            Event::Start(Tag::TableCell) => {
                events.push(event);
                events.extend(anchors.at(line));
                continue;
            }
            // Строки кода: пустой `<span>` в начале строки не виден и в
            // скопированный текст не попадает.
            Event::Text(text) if in_code => {
                for (index, piece) in text.split_inclusive('\n').enumerate() {
                    events.extend(anchors.at(line + index));
                    events.push(Event::Text(CowStr::from(piece.to_string())));
                }
                continue;
            }
            _ => {}
        }
        // Сырой HTML не рвём: якорь попал бы внутрь многострочного тега.
        // Подпись картинки — атрибут, в ней тоже нет места тегам.
        if !in_code && !in_html && images == 0 {
            events.extend(anchors.at(line));
        }
        match &event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::Start(Tag::HtmlBlock) => in_html = true,
            Event::Start(Tag::Image { .. }) => images += 1,
            _ => {}
        }
        events.push(event);
    }
    let mut body = String::new();
    html::push_html(&mut body, events.into_iter());
    let body = strip_remote_images(&body);
    let missing_css = if missing_prefix.is_empty() {
        String::new()
    } else {
        format!(r#"a[href^="{missing_prefix}"] {{ text-decoration: underline dotted; }}"#)
    };
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<style>
  :root {{ color-scheme: light dark; }}
  body {{ font-family: sans-serif; line-height: 1.45; margin: 16px; }}
  pre {{ overflow: auto; padding: 8px; background: rgba(127,127,127,0.12); }}
  code {{ font-family: monospace; }}
  {missing_css}
  img {{ max-width: 100%; }}
  [id^="twl"] {{ display: inline-block; width: 0; height: 1em; vertical-align: top; }}
  pre [id^="twl"] {{ display: inline; }}
</style>
</head>
<body>
{body}
</body>
</html>"#
    )
}

/// Якоря строк `twlN` для прокрутки предпросмотра: номера только растут.
struct Anchors {
    last: Option<usize>,
}

impl Anchors {
    fn at(&mut self, line: usize) -> Option<Event<'static>> {
        if self.last.is_some_and(|last| line <= last) {
            return None;
        }
        self.last = Some(line);
        Some(Event::Html(CowStr::from(format!(
            r#"<span id="twl{line}"></span>"#
        ))))
    }
}

/// Переписывает вики-ссылки и теги в обычные ссылки Markdown до разбора.
struct Rewriter<'a, F: Fn(LocalLink) -> String> {
    from: &'a Path,
    /// Текст текущего файла: по нему ищется заголовок у `[[#Раздел]]`.
    source: &'a str,
    /// Его разделы: в оглавлении из ссылок они нужны каждой строке.
    sections: OnceCell<Sections>,
    pin: Option<&'a Path>,
    lookup: WikiLookup<'a>,
    href: &'a F,
}

impl<F: Fn(LocalLink) -> String> Rewriter<'_, F> {
    /// `body` — текст без шапки. Число строк не меняется.
    fn rewrite(&self, body: &str) -> String {
        let mut out = String::with_capacity(body.len() + 64);
        let mut at = 0;
        for (range, token) in Tokens::new(body, parse_body(body).literal) {
            out.push_str(&body[at..range.start]);
            at = range.end;
            match token {
                Token::Wiki(parts) => out.push_str(&self.wiki_markdown(&parts)),
                Token::Tag(name) => out.push_str(&format!(
                    "[{}]({})",
                    &body[range],
                    (self.href)(LocalLink::Tag { name })
                )),
            }
        }
        out.push_str(&body[at..]);
        out
    }

    /// Строка раздела в этом же файле.
    fn line_here(&self, fragment: &str) -> Option<usize> {
        find_fragment(self.source, fragment, &self.sections)
    }

    fn link_event<'e>(&self, event: Event<'e>) -> Event<'e> {
        match event {
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) if link_type != LinkType::Email => {
                let local = match dest_url.strip_prefix('#') {
                    // Ссылка на раздел этого файла; нет раздела — остаётся как есть.
                    Some(fragment) => self
                        .line_here(&decode_path(fragment).unwrap_or_else(|| fragment.to_string()))
                        .map(|line| LocalLink::Open {
                            path: self.from.to_path_buf(),
                            line: Some(line),
                        }),
                    None => classify_local(&dest_url, self.from),
                };
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: local.map_or(dest_url, |link| CowStr::from((self.href)(link))),
                    title,
                    id,
                })
            }
            other => other,
        }
    }

    fn wiki_markdown(&self, parts: &WikiParts) -> String {
        let target = parts.target;
        let link = if target.is_empty() {
            LocalLink::Open {
                path: self.from.to_path_buf(),
                line: parts.fragment.and_then(|fragment| self.line_here(fragment)),
            }
        } else {
            match self.pin {
                Some(pin) => {
                    let matches = self.lookup.resolve(target, pin);
                    match matches.as_slice() {
                        [only] => LocalLink::Open {
                            path: only.clone(),
                            line: parts
                                .fragment
                                .and_then(|fragment| heading_line(only, fragment)),
                        },
                        [] => LocalLink::Missing {
                            label: target.to_string(),
                        },
                        _ => LocalLink::Pick {
                            name: target.to_string(),
                        },
                    }
                }
                None => LocalLink::Missing {
                    label: target.to_string(),
                },
            }
        };
        format!(
            "[{}]({})",
            escape_label(&wiki_label(parts)),
            (self.href)(link)
        )
    }
}

/// Видимый текст вики-ссылки: подпись, иначе «Заметка > Раздел», как в Obsidian.
fn wiki_label(parts: &WikiParts) -> String {
    if let Some(alias) = parts.alias {
        return alias.to_string();
    }
    match (parts.target, parts.fragment) {
        ("", Some(fragment)) => fragment.to_string(),
        (target, Some(fragment)) => format!("{target} > {fragment}"),
        (target, None) => target.to_string(),
    }
}

/// Подпись вставляется в `[подпись](адрес)` буквально: скобки, `*`, `` ` ``
/// и прочая пунктуация ASCII экранируются, чтобы не сломать ссылку.
fn escape_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Теги заметки: `#тег` в тексте и `tags:` в шапке YAML. Один и тот же тег в обоих местах совпадает.
pub fn extract_tags(source: &str) -> Vec<String> {
    extract_links_and_tags(source).1
}

enum Token<'a> {
    Wiki(WikiParts<'a>),
    Tag(String),
}

/// Вики-ссылки и теги в теле заметки по порядку. Общий проход для
/// предпросмотра и индекса: что открывается в одном, видно и в другом.
struct Tokens<'a> {
    body: &'a str,
    literal: Literal,
    at: usize,
}

impl<'a> Tokens<'a> {
    fn new(body: &'a str, literal: Literal) -> Self {
        Self {
            body,
            literal,
            at: 0,
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = (Range<usize>, Token<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(found) = self.body[self.at..].find(['#', '[']) {
            let at = self.at + found;
            if let Some(end) = self.literal.covering(at) {
                self.at = end;
                continue;
            }
            // `[[#Раздел]]` и `[[Заметка#Раздел]]` — ссылки, а не теги.
            if self.body.as_bytes()[at] == b'[' {
                if let Some(link) = wiki_at(self.body, at) {
                    self.at = link.end;
                    return Some((at..link.end, Token::Wiki(link.parts)));
                }
            } else if let Some(tag) = tag_at(self.body, at) {
                self.at = tag.end;
                return Some((at..tag.end, Token::Tag(tag.name)));
            }
            self.at = at + 1;
        }
        None
    }
}

/// Тело заметки глазами pulldown-cmark, разбор тот же, что у предпросмотра.
struct ParsedBody {
    literal: Literal,
    /// Обычные ссылки: начало и адрес, как его прочёл Markdown.
    links: Vec<(usize, String)>,
}

fn parse_body(body: &str) -> ParsedBody {
    let parser = Parser::new_ext(body, options()).into_offset_iter();
    let mut ranges = definition_ranges(&parser);
    let mut links = Vec::new();
    for (event, range) in parser {
        if !is_literal(&event, &range, body) {
            continue;
        }
        if let Event::Start(Tag::Link {
            link_type,
            dest_url,
            ..
        }) = event
        {
            if link_type != LinkType::Email {
                links.push((range.start, dest_url.into_string()));
            }
        }
        ranges.push(range);
    }
    ParsedBody {
        literal: Literal::new(ranges),
        links,
    }
}

/// Участок, где `#` и `[[` — просто текст: код строчный, блоком в ограде и с
/// отступом, сырой HTML (`<a href="#x">`), обычные ссылки и картинки целиком
/// (`[текст](#раздел)`). `[[1]](адрес)` остаётся вики-ссылкой, как в Obsidian.
pub(crate) fn is_literal(event: &Event, range: &Range<usize>, body: &str) -> bool {
    match event {
        Event::Start(Tag::CodeBlock(_))
        | Event::Start(Tag::HtmlBlock)
        | Event::Code(_)
        | Event::Html(_)
        | Event::InlineHtml(_) => true,
        Event::Start(Tag::Link { .. }) => wiki_at(body, range.start).is_none(),
        Event::Start(Tag::Image { .. }) => wiki_at(body, range.start + 1).is_none(),
        _ => false,
    }
}

/// Определения `[метка]: адрес` событий не дают, но переписывать в них нечего.
pub(crate) fn definition_ranges(parser: &OffsetIter) -> Vec<Range<usize>> {
    let definitions = parser.reference_definitions().iter();
    definitions.map(|(_, link)| link.span.clone()).collect()
}

/// Проход по участкам `is_literal` с растущими смещениями: каждая проверка —
/// без пересчёта с начала. Участки отсортированы и не пересекаются.
pub(crate) struct Literal {
    ranges: Vec<Range<usize>>,
    at: usize,
}

impl Literal {
    pub(crate) fn new(mut ranges: Vec<Range<usize>>) -> Self {
        ranges.retain(|range| range.start < range.end);
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => merged.push(range),
            }
        }
        Self {
            ranges: merged,
            at: 0,
        }
    }

    /// Конец участка, внутри которого лежит `pos`. Смещения не убывают.
    pub(crate) fn covering(&mut self, pos: usize) -> Option<usize> {
        while self
            .ranges
            .get(self.at)
            .is_some_and(|range| range.end <= pos)
        {
            self.at += 1;
        }
        self.ranges
            .get(self.at)
            .filter(|range| range.start <= pos)
            .map(|range| range.end)
    }
}

pub fn canonical_tag(raw: &str) -> Option<String> {
    let raw = raw
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '«' | '»'));
    let raw = raw.strip_prefix('#').unwrap_or(raw).trim();
    if !tag_body_ok(raw) {
        return None;
    }
    Some(raw.to_lowercase())
}

struct FoundTag {
    name: String,
    end: usize,
}

/// Тег `#имя` ровно в `index`. Код и HTML отсекает вызывающий по `Literal`.
fn tag_at(line: &str, index: usize) -> Option<FoundTag> {
    if line.as_bytes().get(index) != Some(&b'#') {
        return None;
    }
    if line[..index].chars().next_back().is_some_and(tag_glue) {
        return None;
    }
    let body_start = index + 1;
    let body_len: usize = line[body_start..]
        .chars()
        .take_while(|ch| is_tag_char(*ch))
        .map(char::len_utf8)
        .sum();
    if body_len == 0 {
        return None;
    }
    let end = body_start + body_len;
    let name = canonical_tag(&line[body_start..end])?;
    Some(FoundTag { name, end })
}

/// Знак перед `#`, с которым это не тег: слово (`C#`), адрес (`a.md#x`)
/// или экранирование (`\#`).
fn tag_glue(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '#' | '/' | '.' | ':' | '?' | '&' | '=' | '-' | '\\'
        )
}

fn is_tag_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/')
}

fn tag_body_ok(body: &str) -> bool {
    if body.is_empty() || body.chars().count() > 80 {
        return false;
    }
    // Как в Obsidian: `#123` — номер, а не тег; нужен хотя бы один не цифровой знак.
    if body.chars().all(|ch| ch.is_numeric() || ch == '/') {
        return false;
    }
    body.split('/').all(|part| {
        let mut chars = part.chars();
        match chars.next() {
            Some(first) if first.is_alphanumeric() || first == '_' => {}
            _ => return false,
        }
        chars.all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-')
    })
}

fn push_tag(tags: &mut Vec<String>, tag: String) {
    if !tags.contains(&tag) {
        tags.push(tag);
    }
}

/// Шапка YAML и тело заметки, оба без метки порядка байтов. Границы те же,
/// что у pulldown-cmark: закрывают `---` или `...`, первая строка не пустая.
pub(crate) fn split_frontmatter(source: &str) -> (Option<&str>, &str) {
    let source = strip_bom(source);
    let mut end = 0;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        end += line.len();
        let bare = line.trim_end();
        let closed = matches!(bare, "---" | "...");
        match index {
            0 if bare == "---" => {}
            0 => break,
            1 if closed || bare.is_empty() => break,
            _ if closed => return (Some(&source[..end]), &source[end..]),
            _ if end > 16_384 => break,
            _ => {}
        }
    }
    (None, source)
}

fn collect_frontmatter_tags(front: &str, tags: &mut Vec<String>) {
    let mut lines = front.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = strip_yaml_comment(line.trim());
        let Some(rest) = trimmed.strip_prefix("tags:") else {
            continue;
        };
        let rest = strip_yaml_comment(rest);
        if rest.is_empty() {
            while let Some(next) = lines.peek() {
                let item = next.trim();
                let Some(item) = item.strip_prefix("- ") else {
                    break;
                };
                if let Some(tag) = canonical_tag(item) {
                    push_tag(tags, tag);
                }
                lines.next();
            }
        } else if let Some(inner) = rest
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        {
            for tag in split_tag_list(inner) {
                push_tag(tags, tag);
            }
        } else {
            for tag in split_tag_list(rest) {
                push_tag(tags, tag);
            }
        }
    }
}

fn strip_yaml_comment(raw: &str) -> &str {
    let mut quote = None;
    for (index, ch) in raw.char_indices() {
        if let Some(mark) = quote {
            if ch == mark {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '#' => return raw[..index].trim(),
            _ => {}
        }
    }
    raw.trim()
}

fn split_tag_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in raw.chars() {
        if let Some(mark) = quote {
            if ch == mark {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            ',' => {
                if let Some(tag) = canonical_tag(&current) {
                    out.push(tag);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if let Some(tag) = canonical_tag(&current) {
        out.push(tag);
    }
    out
}

pub fn encode_path(path: &str) -> String {
    let mut out = String::new();
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn decode_path(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn classify_local(dest: &str, from: &Path) -> Option<LocalLink> {
    let resolved = resolve_markdown(from, dest)?;
    let Some(file) = existing_file(&resolved) else {
        return Some(LocalLink::Missing {
            label: resolved.to_string_lossy().into_owned(),
        });
    };
    let (_, fragment) = split_target(dest);
    let fragment = fragment.map(|value| decode_path(value).unwrap_or_else(|| value.to_string()));
    let line = fragment.and_then(|value| heading_line(&file, &value));
    Some(LocalLink::Open { path: file, line })
}

fn split_target(raw: &str) -> (&str, Option<&str>) {
    let raw = raw.trim();
    let (path, rest) = raw.split_once('#').unwrap_or((raw, ""));
    let path = path.split('?').next().unwrap_or(path).trim();
    let fragment = rest.split('?').next().unwrap_or("").trim();
    if fragment.is_empty() {
        (path, None)
    } else {
        (path, Some(fragment))
    }
}

fn existing_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.extension().is_none() {
        for ext in ["md", "markdown"] {
            let candidate = path.with_extension(ext);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Строка раздела в другом файле, для ссылки `файл.md#раздел` в предпросмотре.
///
/// Раньше целевой файл читался и разбирался заново при каждом построении
/// предпросмотра, для каждой такой ссылки. Теперь ответы помнятся, пока у
/// файла те же время изменения и размер.
fn heading_line(path: &Path, fragment: &str) -> Option<usize> {
    use std::sync::{Mutex, OnceLock};
    type Key = (PathBuf, String);
    type Seen = (std::time::SystemTime, u64, Option<usize>);
    static CACHE: OnceLock<Mutex<HashMap<Key, Seen>>> = OnceLock::new();
    if !has_markdown_ext(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 1_048_576 {
        return None;
    }
    let modified = meta.modified().ok()?;
    let key = (path.to_path_buf(), fragment.to_string());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((when, len, line)) = cache.lock().ok()?.get(&key) {
        if *when == modified && *len == meta.len() {
            return *line;
        }
    }
    let text = std::fs::read_to_string(path).ok()?;
    let line = fragment_line(&text, fragment);
    if let Ok(mut cache) = cache.lock() {
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(key, (modified, meta.len(), line));
    }
    line
}

/// Строка раздела `#Заголовок` или блока `#^метка` в тексте заметки.
/// Заголовок сравнивается без учёта регистра или по слагу; у вложенного
/// `#Глава#Часть` берётся последний.
pub fn fragment_line(text: &str, fragment: &str) -> Option<usize> {
    find_fragment(text, fragment, &OnceCell::new())
}

/// `sections` заполняется, только когда нужны заголовки, и годится для
/// следующих ссылок на тот же текст.
fn find_fragment(text: &str, fragment: &str, sections: &OnceCell<Sections>) -> Option<usize> {
    let fragment = fragment.trim();
    if let Some(block) = fragment.strip_prefix('^') {
        let mark = format!("^{}", block.trim());
        let spaced = format!(" {mark}");
        return strip_bom(text).lines().position(|line| {
            let line = line.trim_end();
            line == mark || line.ends_with(&spaced)
        });
    }
    let wanted = fragment.rsplit('#').next().unwrap_or(fragment).trim();
    if wanted.is_empty() {
        return None;
    }
    sections
        .get_or_init(|| Sections::new(&headings(text)))
        .line(wanted)
}

/// Строки заголовков по написанию. Одинаковые заголовки — остаётся первый.
#[derive(Default)]
struct Sections {
    exact: HashMap<String, usize>,
    slugs: HashMap<String, usize>,
    /// Слаги без дефисов. GitHub выбрасывает знаки препинания из адреса
    /// раздела: `Blocking I/O` — `#blocking-io`, а не `#blocking-i-o`.
    letters: HashMap<String, usize>,
}

impl Sections {
    fn new(headings: &[Heading]) -> Self {
        let mut out = Self::default();
        for heading in headings {
            let slug = slug(&heading.text);
            let lower = heading.text.to_lowercase();
            out.exact.entry(lower).or_insert(heading.line);
            if !slug.is_empty() {
                let letters = slug.replace('-', "");
                out.letters.entry(letters).or_insert(heading.line);
                out.slugs.entry(slug).or_insert(heading.line);
            }
        }
        out
    }

    fn line(&self, wanted: &str) -> Option<usize> {
        let slug = slug(wanted);
        let exact = self.exact.get(&wanted.to_lowercase());
        exact
            .into_iter()
            .chain(self.slugs.get(&slug))
            .min()
            .or_else(|| self.letters.get(&slug.replace('-', "")))
            .copied()
    }
}

pub fn heading_slug(text: &str) -> String {
    slug(text)
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

fn strip_remote_images(html: &str) -> String {
    html.replace("src=\"http://", "src=\"blocked:")
        .replace("src=\"https://", "src=\"blocked:")
        .replace("src='http://", "src='blocked:")
        .replace("src='https://", "src='blocked:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_slug_keeps_numbers_and_words() {
        assert_eq!(heading_slug("1. Как устроена CRM"), "1-как-устроена-crm");
    }

    #[test]
    fn headings_skip_fences() {
        let source = "# Видно\n```\n# Скрыто\n```\n## Ещё\n";
        let found = headings(source);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].text, "Видно");
        assert_eq!(found[0].line, 0);
        assert_eq!(found[1].level, 2);
    }

    #[test]
    fn links_ignore_remote_and_code() {
        let source =
            "См. [локальное](./note.md) и [сайт](https://example.com).\n`[[код]]`\n[[заметка]]\n";
        let links = extract_links(source);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].kind, LinkKind::Markdown);
        assert_eq!(links[0].target, "./note.md");
        assert_eq!(links[1].kind, LinkKind::Wiki);
        assert_eq!(links[1].target, "заметка");
    }

    #[test]
    fn wiki_alias_uses_target_before_bar() {
        let source = "[[имя|подпись]]";
        let links = extract_links(source);
        assert_eq!(links[0].target, "имя");
    }

    #[test]
    fn relative_link_resolves_against_file_dir() {
        let from = Path::new("/repo/docs/index.md");
        let resolved = resolve_markdown(from, "../readme.md#часть").unwrap();
        assert_eq!(resolved, PathBuf::from("/repo/readme.md"));
    }

    #[test]
    fn wiki_unique_stem_and_ambiguous() {
        let pin = Path::new("/repo");
        let files = vec![
            PathBuf::from("/repo/a.md"),
            PathBuf::from("/repo/nested/a.md"),
            PathBuf::from("/repo/nested/b.md"),
        ];
        assert_eq!(resolve_wiki("b", pin, &files).len(), 1);
        assert_eq!(resolve_wiki("a", pin, &files).len(), 2);
        assert_eq!(
            resolve_wiki("nested/b.md", pin, &files),
            vec![PathBuf::from("/repo/nested/b.md")]
        );
    }

    fn href(link: LocalLink) -> String {
        match link {
            LocalLink::Open { path, line } => format!(
                "open:{}:{}",
                path.display(),
                line.map(|value| value.to_string()).unwrap_or_default()
            ),
            LocalLink::Missing { label } => format!("missing:{label}"),
            LocalLink::Pick { name } => format!("pick:{name}"),
            LocalLink::Tag { name } => format!("tag:{name}"),
        }
    }

    #[test]
    fn tags_come_from_hash_and_frontmatter_but_not_headings_or_code() {
        let source = "\
---
tags:
  - Альфа
  - \"#бета\"
title: Заметка
---
# Заголовок
Текст #альфа и C#язык и file.md#часть.
`#скрыто`
```
#нет
```
(#гамма)
";
        assert_eq!(
            extract_tags(source),
            vec!["альфа".to_string(), "бета".to_string(), "гамма".to_string()]
        );
    }

    #[test]
    fn tags_skip_html_indented_code_inline_code_and_numbers() {
        let source = "\
Текст #есть и <a href=\"#якорь\">ссылка</a>.
``код с ` и #внутри`` и `#строчный` и #после
Номер #123 и #2024/10, но #2024год и #п1.
[ссылка](#раздел) и [[#Раздел]] и \\#экран

    #отступ в коде

- пункт

    #продолжение пункта
";
        assert_eq!(
            extract_tags(source),
            vec![
                "есть".to_string(),
                "после".to_string(),
                "2024год".to_string(),
                "п1".to_string(),
                "продолжение".to_string(),
            ]
        );
        let html = render_html(source, Path::new("/repo/index.md"), None, &[], &href, "");
        assert!(html.contains(r##"<a href="#якорь">"##));
        assert!(!html.contains(&format!("tag:{}", encode_path("якорь"))));
        assert!(html.contains(&format!("tag:{}", encode_path("после"))));
        assert!(!html.contains(&format!("tag:{}", encode_path("внутри"))));
        assert!(!html.contains(&format!("tag:{}", encode_path("отступ"))));
        assert!(!html.contains("tag:123"));
    }

    #[test]
    fn long_line_with_many_backticks_and_hashes() {
        let line = "`код` #тег ".repeat(20_000);
        assert_eq!(extract_tags(&line), vec!["тег".to_string()]);
        let html = render_html(&line, Path::new("/repo/index.md"), None, &[], &href, "");
        assert!(html.contains(&format!("tag:{}", encode_path("тег"))));
    }

    #[test]
    fn preview_turns_a_tag_into_a_link() {
        let html = render_html(
            "См. #Тема и [файл](note.md#часть).",
            Path::new("/repo/index.md"),
            None,
            &[],
            &href,
            "missing:",
        );
        assert!(html.contains(&format!("tag:{}", encode_path("тема"))));
        assert!(html.contains("#Тема"));
        assert!(!html.contains("tag:часть"));
    }

    #[test]
    fn html_points_unique_wiki_at_file() {
        let pin = Path::new("/repo");
        let files = vec![PathBuf::from("/repo/заметка.md")];
        let html = render_html(
            "[[заметка]]",
            Path::new("/repo/index.md"),
            Some(pin),
            &files,
            &href,
            "missing:",
        );
        assert!(html.contains("open:"));
        assert!(html.contains("заметка"));
        assert!(!html.contains("twopen:"));
        assert!(!html.contains("https://"));
    }

    #[test]
    fn relative_link_opens_neighbor_file() {
        let dir = std::env::temp_dir().join(format!("verst_links_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.md");
        std::fs::write(&note, "# Часть\nтекст\n").unwrap();
        let from = dir.join("index.md");
        let html = render_html(
            "См. [заметку](note.md#часть) и [сайт](https://example.com).",
            &from,
            None,
            &[],
            &href,
            "missing:",
        );
        assert!(html.contains(&format!("open:{}:0", note.display())));
        assert!(html.contains("https://example.com"));
        let marked = render_html("до\n```\nкод\n```\n", &from, None, &[], &href, "");
        assert!(marked.contains(r#"id="twl0""#));
        assert!(marked.contains(r#"id="twl1""#));
        assert!(marked.contains(r#"<pre><code><span id="twl2"></span>код"#));
        assert!(!marked.contains(r#"id="twl3""#));
        assert!(!html.contains("href=\"note.md\""));
        assert!(!html.contains("twopen:"));
        let missing = render_html("[нет](./missing.md)", &from, None, &[], &href, "missing:");
        assert!(missing.contains("missing:"));
        assert!(!missing.contains("twmissing:"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frontmatter_is_not_a_heading() {
        let source = "---\ntags: [проект]\n# комментарий\n---\n# Заголовок\nтекст\n";
        let html = render_html(source, Path::new("/repo/index.md"), None, &[], &href, "");
        assert!(!html.contains("<hr"));
        assert!(!html.contains("<h2"));
        assert!(!html.contains("проект"));
        assert!(html.contains("<h1>Заголовок</h1>"));
        assert!(html.contains(r#"id="twl4""#));
        let found = headings(source);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "Заголовок");
        assert_eq!(found[0].line, 4);
        assert_eq!(extract_tags(source), vec!["проект".to_string()]);
    }

    #[test]
    fn bom_does_not_hide_heading_or_frontmatter() {
        let source = "\u{feff}# Заголовок\nтекст #тег\n";
        let found = headings(source);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "Заголовок");
        assert_eq!(found[0].line, 0);
        let html = render_html(source, Path::new("/repo/index.md"), None, &[], &href, "");
        assert!(html.contains("<h1>Заголовок</h1>"));
        let source = "\u{feff}---\ntags: [проект]\n---\n# Тема\n";
        let (front, body) = split_frontmatter(source);
        assert_eq!(front, Some("---\ntags: [проект]\n---\n"));
        assert_eq!(body, "# Тема\n");
        assert_eq!(extract_tags(source), vec!["проект".to_string()]);
        assert_eq!(headings(source)[0].line, 3);
        let html = render_html(source, Path::new("/repo/index.md"), None, &[], &href, "");
        assert!(!html.contains("<hr"));
    }

    #[test]
    fn wiki_parts_follow_obsidian() {
        let parts = wiki_parts(" Заметка#Раздел | подпись ").unwrap();
        assert_eq!(parts.target, "Заметка");
        assert_eq!(parts.fragment, Some("Раздел"));
        assert_eq!(parts.alias, Some("подпись"));
        assert_eq!(parts.link, "Заметка#Раздел");
        let block = wiki_parts("Заметка#^блок").unwrap();
        assert_eq!(block.target, "Заметка");
        assert_eq!(block.fragment, Some("^блок"));
        let here = wiki_parts("#Раздел").unwrap();
        assert_eq!(here.target, "");
        assert_eq!(here.fragment, Some("Раздел"));
        let table = wiki_parts("Заметка\\|подпись").unwrap();
        assert_eq!(table.target, "Заметка");
        assert_eq!(table.alias, Some("подпись"));
        assert!(wiki_parts("").is_none());
        assert!(wiki_parts(" | подпись").is_none());
        assert!(wiki_parts("a]b").is_none());
        let line = "до [[Заметка|под]пись]] после";
        let link = wiki_at(line, line.find("[[").unwrap()).unwrap();
        assert_eq!(link.parts.alias, Some("под]пись"));
        assert_eq!(&line[link.shown..link.end], "под]пись]]");
        assert!(wiki_at("[[a[b]]", 0).is_none());
        assert!(wiki_at("[[раз\nдва]]", 0).is_none());
    }

    #[test]
    fn wiki_links_with_section_alias_and_block_point_at_the_note() {
        let source = "[[Заметка#Раздел]] [[Заметка#^блок]] [[Заметка|подпись]] [[#Раздел]] [[a[b]]";
        let links = extract_links(source);
        assert_eq!(links.len(), 3);
        assert!(links
            .iter()
            .all(|link| link.kind == LinkKind::Wiki && link.target == "Заметка"));
    }

    #[test]
    fn wiki_names_ignore_case() {
        let pin = Path::new("/repo");
        let files = vec![
            PathBuf::from("/repo/Заметка.md"),
            PathBuf::from("/repo/Папка/Итоги.MD"),
            PathBuf::from("/repo/Папка/Другое.markdown"),
        ];
        let note = vec![PathBuf::from("/repo/Заметка.md")];
        assert_eq!(resolve_wiki("заметка", pin, &files), note);
        assert_eq!(resolve_wiki("ЗАМЕТКА#Раздел|подпись", pin, &files), note);
        assert_eq!(resolve_wiki("заметка.MD", pin, &files), note);
        assert_eq!(
            resolve_wiki("папка/итоги.md", pin, &files),
            vec![PathBuf::from("/repo/Папка/Итоги.MD")]
        );
        assert_eq!(
            resolve_wiki("Другое.MARKDOWN", pin, &files),
            vec![PathBuf::from("/repo/Папка/Другое.markdown")]
        );
        assert!(resolve_wiki("#Раздел", pin, &files).is_empty());
        assert!(resolve_wiki("нет", pin, &files).is_empty());
    }

    #[test]
    fn wiki_section_opens_heading_line() {
        let dir = std::env::temp_dir().join(format!("verst_wiki_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("Заметка.md");
        std::fs::write(&note, "# Начало\nтекст\n## Второй раздел\nтекст ^блок\n").unwrap();
        let from = dir.join("index.md");
        let files = vec![note.clone()];
        let html = render_html(
            "[[заметка#второй раздел]] [[Заметка#^блок|блок]]\n\n## Здесь\n[[#Здесь]]",
            &from,
            Some(&dir),
            &files,
            &href,
            "missing:",
        );
        // pulldown-cmark кодирует не-ASCII в адресе так же, как encode_path.
        let note_href = encode_path(&note.display().to_string());
        assert!(html.contains(&format!("open:{note_href}:2")));
        assert!(html.contains(&format!("open:{note_href}:3")));
        assert!(html.contains(&format!("open:{}:2", from.display())));
        assert!(html.contains("заметка &gt; второй раздел"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wiki_caption_cannot_break_the_link() {
        let pin = Path::new("/repo");
        let files = vec![PathBuf::from("/repo/a.md")];
        let html = render_html(
            "[[a|под]пись](https://example.com) *x*]]",
            Path::new("/repo/index.md"),
            Some(pin),
            &files,
            &href,
            "missing:",
        );
        assert!(html.contains(&format!(
            r#"<a href="open:{}:">под]пись](https://example.com) *x*</a>"#,
            Path::new("/repo/a.md").display()
        )));
        assert!(!html.contains(r#"href="https://example.com""#));
        let broken = render_html(
            "[[a[b]]",
            Path::new("/repo/index.md"),
            Some(pin),
            &files,
            &href,
            "missing:",
        );
        assert!(!broken.contains("<a "));
    }

    #[test]
    fn path_roundtrip() {
        let raw = "/home/alex/заметка.md";
        let back = decode_path(&encode_path(raw)).unwrap();
        assert_eq!(back, raw);
    }

    fn page(source: &str, from: &Path) -> String {
        render_html(source, from, None, &[], &href, "missing:")
    }

    /// Номера якорей строк по порядку.
    fn anchors(html: &str) -> Vec<usize> {
        html.split(r#"<span id="twl"#)
            .skip(1)
            .map(|rest| rest[..rest.find('"').unwrap()].parse().unwrap())
            .collect()
    }

    #[test]
    fn index_sees_every_link_the_preview_opens() {
        let source = "\
---
up: \"[[Верх]]\"
---
[a](my%20note.md) [b](<my note.md>) [c](a(1).md)
[d](b.md \"заголовок\") [e][r] [[Вики]] и [f]
[много
строк](c.md) `[нет](x.md)` <a@b.c> ![рис](i.png)
[![рис](i.png)](d.md) [см. [[Внутри]]] \\[нет](y.md)

```` md
``` 
[нет](z.md) [[нет]]
```
````

    [[код]]

[r]: ref.md#часть
[f]: <f 1.md>
";
        let links: Vec<(usize, LinkKind, String)> = extract_links(source)
            .into_iter()
            .map(|link| (link.line, link.kind, link.target))
            .collect();
        let md = |line, target: &str| (line, LinkKind::Markdown, target.to_string());
        let wiki = |line, target: &str| (line, LinkKind::Wiki, target.to_string());
        assert_eq!(
            links,
            vec![
                wiki(1, "Верх"),
                md(3, "my%20note.md"),
                md(3, "my note.md"),
                md(3, "a(1).md"),
                md(4, "b.md"),
                md(4, "ref.md#часть"),
                wiki(4, "Вики"),
                md(4, "f 1.md"),
                md(5, "c.md"),
                md(7, "d.md"),
                wiki(7, "Внутри"),
            ]
        );
        assert_eq!(
            resolve_markdown(Path::new("/repo/i.md"), "my%20note.md#x"),
            Some(PathBuf::from("/repo/my note.md"))
        );
    }

    #[test]
    fn section_link_opens_this_file() {
        let from = Path::new("/repo/index.md");
        let source = "# Начало\n[вниз](#второй-раздел) [и](#%D0%BD%D0%B0%D1%87%D0%B0%D0%BB%D0%BE) [нет](#нет)\n\nВторой раздел\n---\n";
        let html = page(source, from);
        assert!(
            html.contains(r#"<a href="open:/repo/index.md:3">вниз</a>"#),
            "{html}"
        );
        assert!(html.contains(r#"<a href="open:/repo/index.md:0">и</a>"#));
        assert!(html.contains(&format!("<a href=\"#{}\">нет</a>", encode_path("нет"))));
        assert!(extract_links(source).is_empty());
        let github = "# Blocking I/O: зачем?\n";
        assert_eq!(fragment_line(github, "blocking-io-зачем"), Some(0));
        assert_eq!(fragment_line(github, "blocking"), None);
    }

    #[test]
    fn preview_anchors_are_unique_and_stay_inside_tables() {
        let source = "\
# Тема
абзац
вторая строка

| а | б |
|---|---|
| 1 | 2 |
| 3 | 4 |

- пункт
  - вложенный

```rust
fn a() {}

let b = \"<b>\";
```

<div
  class=\"x\">
html
</div>

![под
пись](x.png) конец

    отступ
    ещё

последний
";
        let html = page(source, Path::new("/repo/index.md"));
        let seen = anchors(&html);
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
        for line in [0, 1, 2, 4, 6, 7, 9, 10, 12, 13, 14, 15, 18, 23, 26, 27, 29] {
            assert!(seen.contains(&line), "нет строки {line}: {seen:?}");
        }
        assert!(
            html.contains(r#"<tr><td><span id="twl6"></span>1</td>"#),
            "{html}"
        );
        assert!(!html.contains("<tr><span"));
        assert!(!html.contains("</tr><span"));
        assert!(html.contains("<div\n  class=\"x\">\nhtml\n</div>"));
        assert!(html.contains(r#"alt="под пись""#), "{html}");
        // Без якорей текст блока кода прежний.
        let code = &html[html.find("<pre>").unwrap()..html.find("</pre>").unwrap()];
        let mut plain = String::new();
        for (index, part) in code.split("<span id=\"twl").enumerate() {
            plain.push_str(if index == 0 {
                part
            } else {
                part.split_once("</span>").unwrap().1
            });
        }
        assert_eq!(
            plain,
            "<pre><code class=\"language-rust\">fn a() {}\n\nlet b = \"&lt;b&gt;\";\n</code>"
        );
        // CRLF и цитата не сбивают номера.
        let crlf = page(
            "> ```\r\n> а\r\n> б\r\n> ```\r\n\r\nконец\r\n",
            Path::new("/i.md"),
        );
        assert_eq!(anchors(&crlf), vec![0, 1, 2, 5]);
    }

    #[test]
    fn text_between_rules_is_not_hidden_metadata() {
        let source = "первый\n\n---\nмежду линиями\n\n---\n\nконец\n";
        let html = page(source, Path::new("/repo/index.md"));
        assert!(html.contains("между линиями"), "{html}");
    }

    #[test]
    fn headings_follow_the_preview() {
        let source = "\
```` md
```
# нет
```
# и тут нет
````
``` код ``` просто строка
# Видно ##

    # код с отступом

Большой
===
Поменьше
из двух строк
---
~~~
```
# нет
~~~
### `Код` и **жир**
#
";
        let found: Vec<(u8, String, usize)> = headings(source)
            .into_iter()
            .map(|heading| (heading.level, heading.text, heading.line))
            .collect();
        assert_eq!(
            found,
            vec![
                (1, "Видно".to_string(), 7),
                (1, "Большой".to_string(), 11),
                (2, "Поменьше из двух строк".to_string(), 13),
                (3, "`Код` и **жир**".to_string(), 20),
            ]
        );
    }

    #[test]
    fn brackets_without_a_pair_take_linear_time() {
        for piece in ["[", "[[", "[[а", "[а", "`[[`а", "[[[a]"] {
            let text = piece.repeat(200_000 / piece.len());
            let started = std::time::Instant::now();
            extract_links(&text);
            extract_tags(&text);
            page(&text, Path::new("/repo/index.md"));
            crate::markup::mark_spans(&text);
            let took = started.elapsed();
            assert!(took.as_millis() < 1500, "{piece}: {took:?}");
        }
    }

    #[test]
    fn tags_and_wiki_links_skip_definitions_and_image_captions() {
        let source = "![рис #нет](i.png) [x #да] [р][r] [[1]](u.md)\n\n[r]: #тоже-нет\n";
        assert_eq!(extract_tags(source), vec!["да".to_string()]);
        let html = page(source, Path::new("/repo/index.md"));
        assert_eq!(html.matches("tag:").count(), 1, "{html}");
        assert!(html.contains(r#"alt="рис #нет""#), "{html}");
        let links = extract_links(source);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].kind, LinkKind::Wiki);
    }
}
