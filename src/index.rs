use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::markdown;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    ".cache",
    ".venv",
    "venv",
    "__pycache__",
    ".obsidian",
    ".trash",
];
const MAX_MD_FILES: usize = 20_000;
const MAX_SEARCH_BYTES: u64 = 512 * 1024;
/// Больше редактор не открывает; такой файл и в индекс ссылок не читается.
const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct LinkIndex {
    pub files: Vec<PathBuf>,
    pub outgoing: HashMap<PathBuf, Vec<PathBuf>>,
    pub incoming: HashMap<PathBuf, Vec<PathBuf>>,
    pub file_tags: HashMap<PathBuf, Vec<String>>,
    pub tag_files: HashMap<String, Vec<PathBuf>>,
    pub truncated: bool,
    /// Каталог, по которому собран индекс.
    root: PathBuf,
    /// Имена целей (`link_name`), которых файл не нашёл. Когда такой файл
    /// появится, перечитать нужно только эти, а не всё пространство.
    missing: HashMap<PathBuf, Vec<String>>,
    /// Файлы, чьи связи заменил открытый буфер: `missing` о них не знает.
    edited: HashSet<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub path: PathBuf,
    pub line: usize,
    pub preview: String,
}

impl LinkIndex {
    pub fn incoming_of(&self, path: &Path) -> &[PathBuf] {
        Self::edges_of(&self.incoming, path)
    }

    /// Входящие из графа ссылок. Ключ в индексе нормализован, открытый путь
    /// может отличаться: сверку берёт на себя `incoming_of`.
    pub fn incoming_edges(&self, path: &Path) -> Vec<PathBuf> {
        self.incoming_of(path).to_vec()
    }

    pub fn outgoing_of(&self, path: &Path) -> &[PathBuf] {
        Self::edges_of(&self.outgoing, path)
    }

    pub fn files_with_tag(&self, tag: &str) -> &[PathBuf] {
        const NONE: &[PathBuf] = &[];
        self.tag_files.get(tag).map(Vec::as_slice).unwrap_or(NONE)
    }

    /// Подменяет теги одного файла. Так открытый буфер попадает в поиск до полной переиндексации.
    pub fn set_file_tags(&mut self, path: &Path, tags: Vec<String>) {
        let old = self.file_tags.get(path).cloned().unwrap_or_default();
        if old == tags {
            return;
        }
        for tag in &old {
            if tags.contains(tag) {
                continue;
            }
            let Some(files) = self.tag_files.get_mut(tag) else {
                continue;
            };
            files.retain(|item| item != path);
            if files.is_empty() {
                self.tag_files.remove(tag);
            }
        }
        for tag in &tags {
            if old.contains(tag) {
                continue;
            }
            let files = self.tag_files.entry(tag.clone()).or_default();
            if !files.iter().any(|item| item == path) {
                files.push(path.to_path_buf());
                files.sort();
            }
        }
        if tags.is_empty() {
            self.file_tags.remove(path);
        } else {
            self.file_tags.insert(path.to_path_buf(), tags);
        }
    }

    /// Подменяет исходящие одного файла и входящие на его цели.
    /// Так открытый буфер попадает в панель до полной переиндексации.
    pub fn set_file_outgoing(&mut self, path: &Path, targets: Vec<PathBuf>) {
        if !self.edited.contains(path) {
            self.edited.insert(path.to_path_buf());
        }
        self.link_file(path, targets);
    }

    fn link_file(&mut self, path: &Path, targets: Vec<PathBuf>) {
        let old = self.outgoing.get(path).cloned().unwrap_or_default();
        if old == targets {
            return;
        }
        for target in &old {
            if targets.iter().any(|item| item == target) {
                continue;
            }
            let Some(files) = self.incoming.get_mut(target) else {
                continue;
            };
            files.retain(|item| item != path);
            if files.is_empty() {
                self.incoming.remove(target);
            }
        }
        for target in &targets {
            if old.iter().any(|item| item == target) {
                continue;
            }
            // Входящие держим по порядку путей, как после полной сборки.
            let files = self.incoming.entry(target.clone()).or_default();
            if let Err(at) = files.binary_search_by(|item| item.as_path().cmp(path)) {
                files.insert(at, path.to_path_buf());
            }
        }
        if targets.is_empty() {
            self.outgoing.remove(path);
        } else {
            self.outgoing.insert(path.to_path_buf(), targets);
        }
    }

    /// Файл появился на диске или изменился: он сам, его связи и теги
    /// читаются заново, а ссылки на его имя у других файлов оживают.
    pub fn add_file(&mut self, path: PathBuf) {
        self.move_file(None, Some(&path));
    }

    /// Файла больше нет: он уходит из списка, тегов и связей в обе стороны.
    pub fn remove_file(&mut self, path: &Path) {
        self.move_file(Some(path), None);
    }

    /// Файл переименован или перенесён. Зовётся после переноса на диске.
    pub fn rename_file(&mut self, from: &Path, to: &Path) {
        self.move_file(Some(from), Some(to));
    }

    /// Итог тот же, что у полной пересборки, но с диска читаются только сам
    /// файл и те, чьи ссылки могли измениться.
    fn move_file(&mut self, from: Option<&Path>, to: Option<&Path>) {
        let from = from.map(|path| markdown::normalize(path.to_path_buf()));
        let to = to.map(|path| markdown::normalize(path.to_path_buf()));
        let to = to.filter(|path| target_allowed(&self.root, path));
        // Изменился известный файл: чужие ссылки на него остались как были.
        let known = |path: &PathBuf| self.files.binary_search(path).is_ok();
        let same_names = from.is_none() && to.as_ref().is_some_and(known);
        let mut affected = BTreeSet::new();
        if !same_names {
            affected.extend(self.edited.iter().cloned());
        }
        for path in from.iter().chain(&to).filter(|_| !same_names) {
            affected.extend(self.incoming_of(path).iter().cloned());
            let name = link_name(path);
            let waiting = self
                .missing
                .iter()
                .filter(|(_, names)| names.contains(&name));
            affected.extend(waiting.map(|(file, _)| file.clone()));
            // `[[имя]]` вело на тёзку: теперь имя неоднозначно или наоборот.
            for twin in self.files.iter().filter(|file| link_name(file) == name) {
                affected.extend(Self::edges_of(&self.incoming, twin).iter().cloned());
            }
        }
        if let Some(from) = &from {
            if let Ok(at) = self.files.binary_search(from) {
                self.files.remove(at);
            }
            self.link_file(from, Vec::new());
            self.set_file_tags(from, Vec::new());
            self.missing.remove(from);
            self.edited.remove(from);
            affected.remove(from);
        }
        if let Some(to) = to {
            if is_markdown(&to) {
                if let Err(at) = self.files.binary_search(&to) {
                    self.files.insert(at, to.clone());
                }
                affected.insert(to);
            }
        }
        let files = std::mem::take(&mut self.files);
        let lookup = markdown::WikiLookup::new(&files);
        for path in affected {
            // Файлы вне пространства попадают сюда из `edited`.
            if files.binary_search(&path).is_err() {
                continue;
            }
            let mut note = read_note(&path, &self.root, &lookup);
            if let Some(from) = &from {
                // Удаление на диске могло ещё не случиться.
                note.targets.retain(|target| target != from);
            }
            self.link_file(&path, note.targets);
            self.set_file_tags(&path, note.tags);
            if note.missing.is_empty() {
                self.missing.remove(&path);
            } else {
                self.missing.insert(path, note.missing);
            }
        }
        self.files = files;
    }

    /// Список по пути как есть, иначе по нормализованному (`a/./b.md`).
    fn edges_of<'a>(map: &'a HashMap<PathBuf, Vec<PathBuf>>, path: &Path) -> &'a [PathBuf] {
        if let Some(found) = map.get(path) {
            return found;
        }
        let normalized = markdown::normalize(path.to_path_buf());
        if normalized.as_path() != path {
            if let Some(found) = map.get(normalized.as_path()) {
                return found;
            }
        }
        &[]
    }
}

pub fn build_index(pin: &Path) -> LinkIndex {
    build_index_until(pin, &AtomicBool::new(false)).unwrap_or_default()
}

/// Сборка, которая бросается, как только `stop` станет true: тогда `None`.
pub fn build_index_until(pin: &Path, stop: &AtomicBool) -> Option<LinkIndex> {
    let mut index = LinkIndex {
        root: markdown::normalize(pin.to_path_buf()),
        ..LinkIndex::default()
    };
    let mut files = Vec::new();
    collect_md(pin, &mut files, &mut index.truncated, stop);
    files.sort();
    // Таблица имён для вики-ссылок строится один раз на весь проход.
    let lookup = markdown::WikiLookup::new(&files);
    // Файлы отсортированы и обходятся по порядку, поэтому списки входящих
    // и файлов тега тоже получаются отсортированными.
    for file in &files {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let note = read_note(file, pin, &lookup);
        for target in &note.targets {
            let incoming = index.incoming.entry(target.clone()).or_default();
            incoming.push(file.clone());
        }
        if !note.targets.is_empty() {
            index.outgoing.insert(file.clone(), note.targets);
        }
        if !note.missing.is_empty() {
            index.missing.insert(file.clone(), note.missing);
        }
        for tag in &note.tags {
            let files = index.tag_files.entry(tag.clone()).or_default();
            files.push(file.clone());
        }
        if !note.tags.is_empty() {
            index.file_tags.insert(file.clone(), note.tags);
        }
    }
    drop(lookup);
    index.files = files;
    (!stop.load(Ordering::Relaxed)).then_some(index)
}

/// Что индекс знает об одном файле.
#[derive(Default)]
struct Note {
    targets: Vec<PathBuf>,
    missing: Vec<String>,
    tags: Vec<String>,
}

/// Файл, который не прочитать, остаётся в индексе без связей и тегов.
fn read_note(file: &Path, scope: &Path, lookup: &markdown::WikiLookup) -> Note {
    if fs::metadata(file).map_or(true, |meta| meta.len() > MAX_INDEX_BYTES) {
        return Note::default();
    }
    let Ok(text) = fs::read_to_string(file) else {
        return Note::default();
    };
    let (links, tags) = markdown::extract_links_and_tags(&text);
    let mut missing = Vec::new();
    let targets = resolve_links(&links, file, scope, lookup, |link| {
        let path = link.target.split(['#', '?']).next().unwrap_or_default();
        let path = markdown::decode_path(path).unwrap_or_else(|| path.to_string());
        let name = link_name(Path::new(&path));
        if !missing.contains(&name) {
            missing.push(name);
        }
    });
    Note {
        targets,
        missing,
        tags,
    }
}

/// Имя файла, по которому на него ссылаются: без каталога, без `.md` и без
/// учёта регистра.
fn link_name(path: &Path) -> String {
    let name = if markdown::has_markdown_ext(path) {
        path.file_stem()
    } else {
        path.file_name()
    };
    name.map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn collect_md(root: &Path, files: &mut Vec<PathBuf>, truncated: &mut bool, stop: &AtomicBool) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if files.len() >= MAX_MD_FILES {
            *truncated = true;
            return;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() && is_markdown(&path) {
                files.push(path);
                if files.len() >= MAX_MD_FILES {
                    *truncated = true;
                    return;
                }
            }
        }
    }
}

fn is_markdown(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .as_deref(),
        Some("md" | "markdown")
    )
}

pub fn markdown_in(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut truncated = false;
    collect_md(root, &mut files, &mut truncated, &AtomicBool::new(false));
    files
}

pub fn is_within(root: &Path, path: &Path) -> bool {
    path.starts_with(root)
}

/// Пин, внутри которого разрешаются ссылки заметки.
/// Активный пин, если файл лежит в нём; иначе другой запиненный каталог с этим файлом.
pub fn link_scope<'a>(from: &Path, active: &'a Path, pins: &'a [PathBuf]) -> &'a Path {
    if is_within(active, from) {
        return active;
    }
    pins.iter()
        .find(|pin| is_within(pin, from))
        .map(PathBuf::as_path)
        .unwrap_or(active)
}

/// Локальные цели из текста заметки. Удалённые ссылки, код в ограждении и сам файл отбрасываются.
/// Цель остаётся, если файл существует внутри `scope`, даже когда это не Markdown.
pub fn outgoing_targets(
    text: &str,
    from: &Path,
    scope: &Path,
    markdown_files: &[PathBuf],
) -> Vec<PathBuf> {
    resolve_links(
        &markdown::extract_links(text),
        from,
        scope,
        &markdown::WikiLookup::new(markdown_files),
        |_| {},
    )
}

/// `missing` получает ссылки, которые никуда не привели.
fn resolve_links(
    links: &[markdown::RawLink],
    from: &Path,
    scope: &Path,
    lookup: &markdown::WikiLookup,
    mut missing: impl FnMut(&markdown::RawLink),
) -> Vec<PathBuf> {
    let from_norm = markdown::normalize(from.to_path_buf());
    let mut targets = Vec::new();
    let mut seen = HashSet::new();
    for link in links {
        let Some(path) = resolve_outgoing(link, &from_norm, scope, lookup) else {
            missing(link);
            continue;
        };
        if path != from_norm
            && path != from
            && target_allowed(scope, &path)
            && seen.insert(path.clone())
        {
            targets.push(path);
        }
    }
    targets
}

fn resolve_outgoing(
    link: &markdown::RawLink,
    from: &Path,
    scope: &Path,
    lookup: &markdown::WikiLookup,
) -> Option<PathBuf> {
    match link.kind {
        markdown::LinkKind::Markdown => {
            let path = markdown::resolve_markdown(from, &link.target)?;
            locate_file(&path)
        }
        markdown::LinkKind::Wiki => {
            let matches = lookup.resolve(&link.target, scope);
            if matches.len() > 1 {
                return None;
            }
            if let Some(path) = matches.first() {
                if path.is_file() {
                    return Some(markdown::normalize(path.clone()));
                }
            }
            wiki_on_disk(&link.target, scope, from)
        }
    }
}

fn locate_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(markdown::normalize(path.to_path_buf()));
    }
    if path.extension().is_none() {
        for ext in ["md", "markdown"] {
            let candidate = path.with_extension(ext);
            if candidate.is_file() {
                return Some(markdown::normalize(candidate));
            }
        }
    }
    None
}

fn wiki_on_disk(name: &str, scope: &Path, from: &Path) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let relative = Path::new(name);
    let mut candidates = Vec::new();
    if relative.is_absolute() {
        candidates.push(markdown::normalize(relative.to_path_buf()));
    } else {
        candidates.push(markdown::normalize(scope.join(relative)));
        if let Some(parent) = from.parent() {
            candidates.push(markdown::normalize(parent.join(relative)));
        }
    }
    for candidate in candidates {
        if let Some(path) = locate_file(&candidate) {
            if target_allowed(scope, &path) {
                return Some(path);
            }
        }
    }
    None
}

fn target_allowed(scope: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(scope) else {
        return false;
    };
    !rest.components().any(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        let name = name.to_string_lossy();
        SKIP_DIRS.iter().any(|skip| *skip == name.as_ref())
    })
}

pub fn list_text_files(pin: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![pin.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_MD_FILES {
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() && !crate::kind::is_binary(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

pub fn search_pin(pin: &Path, query: &str, limit: usize) -> Vec<SearchHit> {
    search_pin_until(pin, query, limit, &AtomicBool::new(false))
}

/// Поиск, который бросается, как только `stop` станет true: новый набор в
/// поле поиска отменяет прежний обход, а не ждёт его конца.
pub fn search_pin_until(
    pin: &Path,
    query: &str,
    limit: usize,
    stop: &AtomicBool,
) -> Vec<SearchHit> {
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let needle = query.to_lowercase();
    let mut hits = Vec::new();
    let mut stack = vec![pin.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if hits.len() >= limit || stop.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if hits.len() >= limit || stop.load(Ordering::Relaxed) {
                break;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if !SKIP_DIRS.contains(&name.as_ref()) {
                    stack.push(path);
                }
                continue;
            }
            if !file_type.is_file() || !searchable(&path) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            let text_lower = text.to_lowercase();
            if !text_lower.contains(&needle) {
                continue;
            }
            for (line, raw) in text.lines().enumerate() {
                if raw.to_lowercase().contains(&needle) {
                    let mut preview = raw.trim().to_string();
                    if preview.chars().count() > 160 {
                        preview = preview.chars().take(160).collect();
                    }
                    hits.push(SearchHit {
                        path: path.clone(),
                        line,
                        preview,
                    });
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        }
    }
    hits
}

fn searchable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.len() <= MAX_SEARCH_BYTES && !crate::kind::is_binary(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_search_returns_nothing() {
        let dir = std::env::temp_dir().join(format!("verst_stop_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("а.md"), "искомое слово").unwrap();
        let go = AtomicBool::new(false);
        assert_eq!(search_pin_until(&dir, "искомое", 10, &go).len(), 1);
        let stop = AtomicBool::new(true);
        assert!(search_pin_until(&dir, "искомое", 10, &stop).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_connects_markdown_and_wiki() {
        let root =
            std::env::temp_dir().join(format!("text_workspace_index_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::write(root.join("a.md"), "Ссылка [b](./nested/b.md) и [[c]]\n").unwrap();
        fs::write(root.join("nested/b.md"), "назад [a](../a.md)\n").unwrap();
        fs::write(root.join("c.md"), "пусто\n").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/hidden.md"), "[[a]]\n").unwrap();

        let index = build_index(&root);
        assert!(index
            .files
            .iter()
            .all(|path| !path.components().any(|c| c.as_os_str() == ".git")));
        let a = root.join("a.md");
        let outgoing = index.outgoing_of(&a);
        assert!(outgoing.iter().any(|path| path.ends_with("nested/b.md")));
        assert!(outgoing.iter().any(|path| path.ends_with("c.md")));
        assert!(index
            .incoming_of(&root.join("c.md"))
            .iter()
            .any(|path| path.ends_with("a.md")));

        let hits = search_pin(&root, "пусто", 10);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("c.md"));

        fs::write(
            root.join("a.md"),
            "---\ntags: [общая]\n---\n# Заголовок\n#уникальная\n",
        )
        .unwrap();
        fs::write(root.join("c.md"), "тоже #общая\n").unwrap();
        fs::write(
            root.join("d.md"),
            "\u{feff}---\ntags: [общая]\n---\n[[c]]\n",
        )
        .unwrap();
        let index = build_index(&root);
        assert_eq!(index.files_with_tag("общая").len(), 3);
        assert!(index
            .outgoing_of(&root.join("d.md"))
            .iter()
            .any(|path| path.ends_with("c.md")));
        assert_eq!(index.files_with_tag("уникальная").len(), 1);
        assert!(index.files_with_tag("заголовок").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn outgoing_keeps_existing_files_and_skips_remote_code_and_self() {
        let root =
            std::env::temp_dir().join(format!("text_workspace_out_files_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        let outside =
            std::env::temp_dir().join(format!("text_workspace_out_side_{}", std::process::id()));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("ext.md"), "вне\n").unwrap();
        let agents = root.join("AGENTS.md");
        let body = format!(
            "Читать вместе с [`README.md`](README.md) и [`docs/library.md`](docs/library.md).\n\
             Скрипт [run.sh](run.sh) и [себя](AGENTS.md).\n\
             [сайт](https://example.com) и [вне]({}).\n\
             `[скрыто](hidden.sh)`\n\
             ```\n\
             [в коде](hidden.sh)\n\
             ```\n",
            outside.join("ext.md").display()
        );
        fs::write(&agents, body).unwrap();
        fs::write(root.join("README.md"), "readme\n").unwrap();
        fs::write(root.join("docs/library.md"), "lib\n").unwrap();
        fs::write(root.join("run.sh"), "echo\n").unwrap();
        fs::write(root.join("hidden.sh"), "no\n").unwrap();

        let index = build_index(&root);
        let outgoing = index.outgoing_of(&agents);
        assert!(outgoing.iter().any(|path| path.ends_with("README.md")));
        assert!(outgoing
            .iter()
            .any(|path| path.ends_with("docs/library.md")));
        assert!(outgoing.iter().any(|path| path.ends_with("run.sh")));
        assert_eq!(outgoing.len(), 3);
        assert!(outgoing.iter().all(|path| path != &agents));
        assert!(outgoing.iter().all(|path| !path.ends_with("hidden.sh")));
        assert!(outgoing.iter().all(|path| !path.ends_with("ext.md")));

        fs::write(root.join("c.md"), "новая\n").unwrap();
        let text = "См. [заметку](c.md)\n";
        let targets = outgoing_targets(text, &agents, &root, &index.files);
        let mut index = index;
        index.set_file_outgoing(&agents, targets);
        assert!(index
            .outgoing_of(&agents)
            .iter()
            .any(|path| path.ends_with("c.md")));
        assert!(index
            .incoming_of(&root.join("c.md"))
            .iter()
            .any(|path| path == &agents));
        assert!(index
            .incoming_of(&root.join("README.md"))
            .iter()
            .all(|path| path != &agents));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn note_outside_active_pin_lists_links_inside_its_own_pin() {
        let root =
            std::env::temp_dir().join(format!("text_workspace_out_pins_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let models = root.join("metamodels");
        let active = root.join("monorepo");
        fs::create_dir_all(models.join("docs")).unwrap();
        fs::create_dir_all(&active).unwrap();
        let agents = models.join("AGENTS.md");
        fs::write(
            &agents,
            "Читать вместе с [`README.md`](README.md) и [`docs/library.md`](docs/library.md).\n\
             [чужое](../monorepo/README.md)\n",
        )
        .unwrap();
        fs::write(models.join("README.md"), "a\n").unwrap();
        fs::write(models.join("docs/library.md"), "b\n").unwrap();
        fs::write(active.join("README.md"), "c\n").unwrap();
        fs::write(models.join("todo.txt"), "t\n").unwrap();
        fs::write(models.join("wiki.md"), "См. [[todo.txt]]\n").unwrap();

        let pins = vec![models.clone(), active.clone()];
        let scope = link_scope(&agents, &active, &pins);
        assert_eq!(scope, models.as_path());
        let text = fs::read_to_string(&agents).unwrap();
        let targets = outgoing_targets(&text, &agents, scope, &[]);
        assert!(targets
            .iter()
            .any(|path| path.ends_with("metamodels/README.md")));
        assert!(targets.iter().any(|path| path.ends_with("docs/library.md")));
        assert!(targets
            .iter()
            .all(|path| !path.ends_with("monorepo/README.md")));
        assert_eq!(targets.len(), 2);

        let active_index = build_index(&active);
        assert!(active_index.incoming_edges(&agents).is_empty());

        fs::write(models.join("README.md"), "См. [правила](AGENTS.md)\n").unwrap();
        let scope_index = build_index(&models);
        assert!(scope_index
            .incoming_edges(&agents)
            .iter()
            .any(|path| path.ends_with("README.md")));

        let wiki = fs::read_to_string(models.join("wiki.md")).unwrap();
        let wiki_files = markdown_in(&models);
        let wiki_targets = outgoing_targets(&wiki, &models.join("wiki.md"), &models, &wiki_files);
        assert!(wiki_targets.iter().any(|path| path.ends_with("todo.txt")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn incremental_incoming_stays_sorted_like_full_build() {
        let root =
            std::env::temp_dir().join(format!("text_workspace_incoming_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("цель.md"), "пусто\n").unwrap();
        fs::write(root.join("яблоко.md"), "[[цель]]\n").unwrap();
        fs::write(root.join("борщ.md"), "[[цель]]\n").unwrap();
        fs::write(root.join("арбуз.md"), "текст\n").unwrap();
        let mut index = build_index(&root);
        let target = root.join("цель.md");
        assert_eq!(
            index.incoming_of(&target),
            [root.join("борщ.md"), root.join("яблоко.md")]
        );
        let text = "[[Цель]]\n";
        let from = root.join("арбуз.md");
        let targets = outgoing_targets(text, &from, &root, &index.files);
        index.set_file_outgoing(&from, targets);
        fs::write(&from, text).unwrap();
        let full = build_index(&root);
        assert_eq!(index.incoming_of(&target), full.incoming_of(&target));
        assert_eq!(
            index.incoming_edges(&root.join(".").join("цель.md")),
            [
                root.join("арбуз.md"),
                root.join("борщ.md"),
                root.join("яблоко.md")
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_skips_tool_dirs_and_huge_files() {
        let root = std::env::temp_dir().join(format!("text_workspace_skip_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in [
            ".venv",
            "venv",
            "__pycache__",
            ".obsidian",
            ".trash",
            "заметки",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("внутри.md"), "[[цель]]\n").unwrap();
        }
        fs::write(root.join("цель.md"), "пусто\n").unwrap();
        let mut huge = String::from("[[цель]] #большой\n");
        huge.push_str(&"а".repeat((MAX_INDEX_BYTES / 2) as usize + 1));
        fs::write(root.join("огромный.md"), huge).unwrap();
        let index = build_index(&root);
        assert_eq!(index.files.len(), 3);
        assert_eq!(
            index.incoming_of(&root.join("цель.md")),
            [root.join("заметки").join("внутри.md")]
        );
        assert!(index.files_with_tag("большой").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn outgoing_lookup_accepts_a_dot_segment() {
        let mut index = LinkIndex::default();
        let key = PathBuf::from("/tmp/notes/a.md");
        index
            .outgoing
            .insert(key, vec![PathBuf::from("/tmp/notes/b.md")]);
        let aliased = PathBuf::from("/tmp/notes/./a.md");
        assert_eq!(index.outgoing_of(&aliased).len(), 1);
    }

    /// После каждой правки индекс совпадает с собранным заново.
    fn assert_fresh(index: &LinkIndex, root: &Path) {
        let full = build_index(root);
        assert_eq!(index.files, full.files);
        assert_eq!(index.outgoing, full.outgoing);
        assert_eq!(index.incoming, full.incoming);
        assert_eq!(index.file_tags, full.file_tags);
        assert_eq!(index.tag_files, full.tag_files);
        assert_eq!(index.missing, full.missing);
    }

    #[test]
    fn index_follows_files_on_disk() {
        let root = std::env::temp_dir().join(format!("verst_live_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("папка")).unwrap();
        let put = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();
        put(
            "а.md",
            "[[новая]] [n](папка/%D0%BD%D0%BE%D0%B2%D0%B0%D1%8F.md) #общий [[план.txt]]\n",
        );
        put("б.md", "[[Новая#Раздел]] [[в]] #общий\n");
        put("в.md", "[а](а.md) [[б]]\n");
        let mut index = build_index(&root);
        assert!(index.incoming_of(&root.join("новая.md")).is_empty());

        put("новая.md", "[[а]] #общий #новый\n");
        index.add_file(root.join("новая.md"));
        assert_fresh(&index, &root);
        assert_eq!(
            index.incoming_of(&root.join("новая.md")),
            [root.join("а.md"), root.join("б.md")]
        );
        assert_eq!(index.files_with_tag("общий").len(), 3);

        // Тёзка делает `[[новая]]` неоднозначной, его удаление — снова ясной.
        put("папка/новая.md", "[вверх](../в.md)\n");
        index.add_file(root.join("папка/./новая.md"));
        assert_fresh(&index, &root);
        fs::remove_file(root.join("папка/новая.md")).unwrap();
        index.remove_file(&root.join("папка/новая.md"));
        assert_fresh(&index, &root);

        fs::rename(root.join("новая.md"), root.join("папка/старая.md")).unwrap();
        index.rename_file(&root.join("новая.md"), &root.join("папка/старая.md"));
        assert_fresh(&index, &root);
        assert_eq!(
            index.files_with_tag("новый"),
            [root.join("папка/старая.md")]
        );

        // Уже известный файл перечитывается.
        put("а.md", "[[старая]] #иной\n");
        index.add_file(root.join("а.md"));
        assert_fresh(&index, &root);

        // Не Markdown в списке не появляется, но ссылка на него оживает.
        put("б.md", "[[план.txt]]\n");
        index.add_file(root.join("б.md"));
        put("план.txt", "текст\n");
        index.add_file(root.join("план.txt"));
        assert_fresh(&index, &root);
        assert_eq!(index.incoming_of(&root.join("план.txt")).len(), 1);

        // Ссылка набрана в открытом файле: буфер отдал только найденные цели.
        put("в.md", "[[ещё]]\n");
        index.set_file_outgoing(&root.join("в.md"), Vec::new());
        put("ещё.md", "\n");
        index.add_file(root.join("ещё.md"));
        assert_fresh(&index, &root);
        assert_eq!(index.incoming_of(&root.join("ещё.md")).len(), 1);

        // Служебные каталоги и чужие файлы не добавляются; ушедший за
        // пределы пространства файл из индекса пропадает.
        fs::create_dir_all(root.join(".git")).unwrap();
        put(".git/x.md", "[[а]]\n");
        index.add_file(root.join(".git/x.md"));
        index.add_file(PathBuf::from("/нет/такого.md"));
        fs::rename(root.join("ещё.md"), root.join(".git/ещё.md")).unwrap();
        index.rename_file(&root.join("ещё.md"), &root.join(".git/ещё.md"));
        assert_fresh(&index, &root);

        // Индекс узнал об удалении раньше диска.
        index.remove_file(&root.join("а.md"));
        assert!(index.incoming_of(&root.join("а.md")).is_empty());
        assert!(index.outgoing_of(&root.join("а.md")).is_empty());
        assert!(!index.files.contains(&root.join("а.md")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stopped_build_returns_nothing() {
        let root = std::env::temp_dir().join(format!("verst_stop_ix_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("а.md"), "[[а]]\n").unwrap();
        assert!(build_index_until(&root, &AtomicBool::new(true)).is_none());
        let index = build_index_until(&root, &AtomicBool::new(false)).unwrap();
        assert_eq!(index.files.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn index_sees_encoded_and_reference_links() {
        let root = std::env::temp_dir().join(format!("verst_enc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for name in ["my note.md", "a(1).md", "b.md", "c.md"] {
            fs::write(root.join(name), "\n").unwrap();
        }
        let text = "[1](my%20note.md) [2](a(1).md) [3](b.md \"имя\") [4][r]\n\n[r]: <c.md>\n";
        fs::write(root.join("i.md"), text).unwrap();
        let index = build_index(&root);
        assert_eq!(index.outgoing_of(&root.join("i.md")).len(), 4);
        let _ = fs::remove_dir_all(&root);
    }
}
