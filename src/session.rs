use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::places;
use crate::seams::{self, PanelSide};
use crate::zoom::{self, BASE_PT};

pub const OPEN_LIMIT_DEFAULT: u32 = 5;
pub const OPEN_LIMIT_MIN: u32 = 1;
pub const OPEN_LIMIT_MAX: u32 = 50;
pub const MIN_WINDOW_WIDTH: i32 = 960;
pub const MIN_WINDOW_HEIGHT: i32 = 600;
pub const NAV_MIN_WIDTH: i32 = 220;
pub const NAV_MAX_WIDTH: i32 = 480;
pub const INFO_MIN_WIDTH: i32 = 220;
pub const INFO_MAX_WIDTH: i32 = 720;
pub const DOCK_RAIL_WIDTH: i32 = 44;
pub const ACTIVITY_WIDTH: i32 = 48;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Edit,
    Preview,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Preview => "preview",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "preview" => Self::Preview,
            // Раньше Markdown писал отдельный render. Это то же редактирование.
            _ => Self::Edit,
        }
    }
}

impl Serialize for ViewMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ViewMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::parse(&value))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    #[serde(default)]
    pub pins: Vec<PathBuf>,
    #[serde(default)]
    pub active_pin: Option<usize>,
    #[serde(default)]
    pub open_files: Vec<PathBuf>,
    #[serde(default = "default_panes")]
    pub pane_paths: Vec<Option<PathBuf>>,
    #[serde(default)]
    pub focused_pane: usize,
    #[serde(default)]
    pub split: bool,
    #[serde(default = "default_zoom")]
    pub zoom_pt: i32,
    /// Масштаб редактора и предпросмотра. 0 в файле — взять zoom_pt.
    #[serde(default)]
    pub text_pt: i32,
    #[serde(default = "default_theme")]
    pub theme: String,
    /// В каком виде открывается следующий файл.
    #[serde(default)]
    pub open_mode: ViewMode,
    /// Текущий вид открытого файла, отдельно от настройки по умолчанию.
    #[serde(default)]
    pub view_mode: ViewMode,
    #[serde(default = "default_window_width")]
    pub window_width: i32,
    #[serde(default = "default_window_height")]
    pub window_height: i32,
    #[serde(default)]
    pub left_page: u32,
    #[serde(default)]
    pub right_page: u32,
    /// Устойчивое имя левой вкладки: disk, workspace, notes, history.
    #[serde(default)]
    pub left_panel: String,
    /// Устойчивое имя правой вкладки: outline, search, backlinks (в меню «Ссылки»), graph.
    #[serde(default)]
    pub right_panel: String,
    #[serde(default)]
    pub carets: Vec<CaretPlace>,
    /// Закреплённые файлы, в порядке закрепления: новые сверху.
    #[serde(default)]
    pub pinned_files: Vec<PathBuf>,
    /// Недавно открытые файлы, новые сверху.
    #[serde(default)]
    pub recent_files: Vec<PathBuf>,
    /// Сколько файлов держать в списке открытых. Лишние закрываются с самых давних.
    #[serde(default = "default_open_limit")]
    pub open_limit: u32,
    /// Перенос длинных строк по ширине редактора. Включён, если в сессии не указан.
    #[serde(default = "default_true")]
    pub word_wrap: bool,
    /// В каком виде оставался каждый файл: редактирование или просмотр.
    #[serde(default)]
    pub file_modes: Vec<FileMode>,
    /// Тег, по которому отфильтрованы быстрые заметки. Пусто — показать все.
    #[serde(default)]
    pub note_tag: Option<String>,
    /// Порядок вкладок слева. Пустой список дополняется обычным порядком.
    /// Ключ новый: под `left_order` старые версии записывали порядок по
    /// умолчанию своего времени (при чтении он отбрасывался), и его возврат
    /// сдвинул бы панель «Открытые» на старое место у всех обновившихся.
    #[serde(default, rename = "left_tab_order")]
    pub left_order: Vec<String>,
    #[serde(default)]
    pub right_order: Vec<String>,
    /// flat, created, modified или tags.
    #[serde(default = "default_note_group")]
    pub note_group: String,
    /// Раскрыт ли список тегов в заметках. По умолчанию свёрнут.
    #[serde(default)]
    pub note_tags_open: bool,
    #[serde(default = "default_true")]
    pub nav_open: bool,
    #[serde(default = "default_true")]
    pub nav_pinned: bool,
    #[serde(default = "default_true")]
    pub info_open: bool,
    #[serde(default = "default_true")]
    pub info_pinned: bool,
    #[serde(default = "default_nav_width")]
    pub nav_width: i32,
    #[serde(default = "default_info_width")]
    pub info_width: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMode {
    pub path: PathBuf,
    pub mode: ViewMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaretPlace {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
}

fn default_panes() -> Vec<Option<PathBuf>> {
    vec![None, None]
}

fn default_zoom() -> i32 {
    BASE_PT
}

fn default_theme() -> String {
    "Adwaita".to_string()
}

fn default_window_width() -> i32 {
    1280
}

fn default_window_height() -> i32 {
    800
}

fn default_open_limit() -> u32 {
    OPEN_LIMIT_DEFAULT
}

fn default_true() -> bool {
    true
}

fn default_note_group() -> String {
    "flat".to_string()
}

fn default_nav_width() -> i32 {
    280
}

fn default_info_width() -> i32 {
    320
}

impl Default for Session {
    fn default() -> Self {
        Self {
            pins: Vec::new(),
            active_pin: None,
            open_files: Vec::new(),
            pane_paths: default_panes(),
            focused_pane: 0,
            split: false,
            zoom_pt: BASE_PT,
            text_pt: BASE_PT,
            theme: default_theme(),
            open_mode: ViewMode::Edit,
            view_mode: ViewMode::Edit,
            window_width: default_window_width(),
            window_height: default_window_height(),
            left_page: 0,
            right_page: 0,
            left_panel: "disk".to_string(),
            right_panel: "outline".to_string(),
            carets: Vec::new(),
            pinned_files: Vec::new(),
            recent_files: Vec::new(),
            open_limit: OPEN_LIMIT_DEFAULT,
            // Длинные строки переносятся по ширине окна; в файл ничего не добавляется.
            word_wrap: true,
            file_modes: Vec::new(),
            note_tag: None,
            left_order: Vec::new(),
            right_order: Vec::new(),
            note_group: default_note_group(),
            note_tags_open: false,
            nav_open: true,
            nav_pinned: true,
            info_open: true,
            info_pinned: true,
            nav_width: default_nav_width(),
            info_width: default_info_width(),
        }
    }
}

impl Session {
    pub fn config_path() -> PathBuf {
        config_dir().join("session.json")
    }

    pub fn active_pin_path(&self) -> Option<&Path> {
        self.active_pin
            .and_then(|i| self.pins.get(i))
            .map(PathBuf::as_path)
    }

    pub fn load() -> Self {
        Self::load_from(&Self::config_path())
    }

    fn load_from(path: &Path) -> Self {
        // Битый файл не затираем первым же сохранением: откладываем рядом,
        // чтобы его можно было посмотреть или вернуть.
        let set_aside = || {
            let _ = fs::rename(path, path.with_extension("json.bad"));
            Self::default()
        };
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            // Не UTF-8, нет прав, ошибка диска.
            Err(_) => return set_aside(),
        };
        // Метаданные здесь не читаем. Ошибка stat до окна стирала открытые
        // файлы или держала старт, пока диск не ответит. Пропавшие пути
        // снимает отдельный проход уже после показа окна.
        match Self::from_json(&text) {
            Some(session) => session,
            None if text.trim().is_empty() => Self::default(),
            None => set_aside(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        use std::io::Write;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // JSON не умеет пути не в UTF-8 (например, имена из Windows-архива).
        // Раньше ошибка превращалась в "{}" и стирала всю сессию.
        let text = match serde_json::to_string_pretty(self) {
            Ok(text) => text,
            Err(_) => serde_json::to_string_pretty(&self.without_foreign_paths())
                .map_err(std::io::Error::other)?,
        };
        let tmp = path.with_extension("json.tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)
    }

    /// Копия без путей, которые нельзя записать в JSON.
    fn without_foreign_paths(&self) -> Self {
        let ok = |path: &PathBuf| path.to_str().is_some();
        let mut copy = self.clone();
        let active = self.active_pin.and_then(|i| self.pins.get(i)).cloned();
        copy.pins.retain(ok);
        copy.active_pin = active.and_then(|pin| copy.pins.iter().position(|p| *p == pin));
        copy.open_files.retain(ok);
        for pane in &mut copy.pane_paths {
            if pane.as_ref().is_some_and(|path| !ok(path)) {
                *pane = None;
            }
        }
        copy.pinned_files.retain(ok);
        copy.recent_files.retain(ok);
        copy.carets.retain(|place| ok(&place.path));
        copy.file_modes.retain(|mode| ok(&mode.path));
        copy
    }

    pub fn from_json(text: &str) -> Option<Self> {
        let mut session: Session = serde_json::from_str(text).ok()?;
        session.normalize();
        Some(session)
    }

    pub fn normalize(&mut self) {
        places::dedupe(&mut self.pins);
        places::dedupe(&mut self.open_files);
        places::dedupe(&mut self.pinned_files);
        places::dedupe(&mut self.recent_files);
        self.recent_files.truncate(places::RECENT_CAP);
        if self.pane_paths.len() < 2 {
            self.pane_paths.resize(2, None);
        } else if self.pane_paths.len() > 2 {
            self.pane_paths.truncate(2);
        }
        if self.focused_pane > 1 {
            self.focused_pane = 0;
        }
        if self.active_pin.is_some_and(|i| i >= self.pins.len()) {
            self.active_pin = if self.pins.is_empty() { None } else { Some(0) };
        }
        self.zoom_pt = zoom::clamp_pt(self.zoom_pt);
        if self.text_pt < zoom::MIN_PT {
            self.text_pt = self.zoom_pt;
        }
        self.text_pt = zoom::clamp_pt(self.text_pt);
        if self.theme.is_empty() {
            self.theme = default_theme();
        }
        self.left_panel = seams::canonical_panel(PanelSide::Left, &self.left_panel, self.left_page);
        self.right_panel =
            seams::canonical_panel(PanelSide::Right, &self.right_panel, self.right_page);
        self.left_page = seams::panel_index(&self.left_panel).unwrap_or(0);
        self.right_page = seams::panel_index(&self.right_panel).unwrap_or(0);
        self.left_order = seams::ordered_ids(PanelSide::Left, &self.left_order);
        self.right_order = seams::ordered_ids(PanelSide::Right, &self.right_order);
        self.note_group = crate::notes::note_group(&self.note_group)
            .as_str()
            .to_string();
        if !(NAV_MIN_WIDTH..=NAV_MAX_WIDTH).contains(&self.nav_width) {
            self.nav_width = default_nav_width();
        }
        if !(INFO_MIN_WIDTH..=INFO_MAX_WIDTH).contains(&self.info_width) {
            self.info_width = default_info_width();
        }
        self.window_width = self.window_width.clamp(MIN_WINDOW_WIDTH, 8000);
        self.window_height = self.window_height.clamp(MIN_WINDOW_HEIGHT, 8000);
        dedupe_carets(&mut self.carets);
        trim_carets(&mut self.carets);
        for path in self.pane_paths.clone().into_iter().flatten() {
            if !self.open_files.iter().any(|open| open == &path) {
                self.open_files.push(path);
            }
        }
        self.open_limit = self.open_limit.clamp(OPEN_LIMIT_MIN, OPEN_LIMIT_MAX);
        trim_open_files(self);
        dedupe_file_modes(&mut self.file_modes);
        if self.file_modes.is_empty() {
            let mode = self.view_mode;
            let paths = self.open_files.clone();
            for path in paths {
                self.remember_mode(path, mode);
            }
        }
    }

    pub fn mode_of(&self, path: &Path) -> Option<ViewMode> {
        self.file_modes
            .iter()
            .rev()
            .find(|item| item.path == path)
            .map(|item| item.mode)
    }

    pub fn remember_mode(&mut self, path: PathBuf, mode: ViewMode) {
        self.file_modes.retain(|item| item.path != path);
        self.file_modes.push(FileMode { path, mode });
        const CAP: usize = 200;
        if self.file_modes.len() > CAP {
            let extra = self.file_modes.len() - CAP;
            self.file_modes.drain(0..extra);
        }
    }

    /// Убрать пространство. Активное остаётся тем же: его номер ищется заново
    /// по пути. Если убрано само активное, активным становится первое.
    pub fn remove_pin(&mut self, path: &Path) {
        let active = self.active_pin_path().map(Path::to_path_buf);
        self.pins.retain(|pin| pin != path);
        self.active_pin = active.and_then(|active| {
            let same = self.pins.iter().position(|pin| *pin == active);
            same.or((!self.pins.is_empty()).then_some(0))
        });
    }

    /// Какие открытые файлы закрыть, чтобы уложиться в `open_limit`: сначала
    /// давно не открывавшиеся. Файлы на панелях и из `keep` не закрываются,
    /// даже если лимит из-за них превышен.
    pub fn surplus_open(&self, keep: &[PathBuf]) -> Vec<PathBuf> {
        let extra = self
            .open_files
            .len()
            .saturating_sub(self.open_limit as usize);
        if extra == 0 {
            return Vec::new();
        }
        let mut closable: Vec<&PathBuf> = self
            .open_files
            .iter()
            .filter(|open| {
                !keep.contains(open) && !self.pane_paths.iter().flatten().any(|pane| pane == *open)
            })
            .collect();
        // Недавние идут от новых к старым; файла нет в списке — он самый давний.
        // Сортировка устойчивая: при равенстве раньше закрывается открытый раньше.
        closable.sort_by_key(|open| {
            let age = self.recent_files.iter().position(|recent| recent == *open);
            std::cmp::Reverse(age.unwrap_or(usize::MAX))
        });
        closable.into_iter().take(extra).cloned().collect()
    }

    /// Файлы, которых точно больше нет. Пространства и закреплённые файлы
    /// сюда не попадают никогда: их убирает только пользователь.
    pub fn sweep_missing(&self) -> SessionSweep {
        let paths = self
            .open_files
            .iter()
            .chain(&self.recent_files)
            .chain(self.pane_paths.iter().flatten())
            .chain(self.carets.iter().map(|place| &place.path))
            .chain(self.file_modes.iter().map(|item| &item.path));
        let mut seen = std::collections::HashSet::new();
        let mut files = Vec::new();
        for path in paths {
            if seen.insert(path) && !self.pinned_files.contains(path) && file_is_gone(path) {
                files.push(path.clone());
            }
        }
        SessionSweep {
            pins: Vec::new(),
            files,
        }
    }
}

/// Пути сессии, которых больше нет на диске.
#[derive(Debug, Clone, Default)]
pub struct SessionSweep {
    /// Всегда пусто: пространства сами не забываются.
    pub pins: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

/// Файла точно нет, а каталог, где он лежал, на месте и не пуст. Пропавший
/// или пустой каталог — скорее неподключённый диск или общая папка, ошибка
/// чтения — нет прав или диск не ответил: такой файл забывать рано.
fn file_is_gone(path: &Path) -> bool {
    // Сама ссылка, а не её цель: цель может быть на неподключённом диске.
    let gone = match fs::symlink_metadata(path) {
        Ok(meta) => meta.is_dir(),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    let folder_has_files = || {
        path.parent()
            .and_then(|parent| fs::read_dir(parent).ok())
            .is_some_and(|mut entries| entries.next().is_some())
    };
    gone && folder_has_files()
}

const CARET_CAP: usize = 200;

/// Место курсора в файле. Свежее идёт последним, старые сверх предела уходят.
pub fn remember_caret(carets: &mut Vec<CaretPlace>, place: CaretPlace) {
    carets.retain(|item| item.path != place.path);
    carets.push(place);
    trim_carets(carets);
}

fn trim_carets(carets: &mut Vec<CaretPlace>) {
    let extra = carets.len().saturating_sub(CARET_CAP);
    carets.drain(..extra);
}

/// Новый файл дописывается в конец. Уже открытый остаётся на своём месте.
pub fn remember_open(open_files: &mut Vec<PathBuf>, path: PathBuf) {
    if !open_files.iter().any(|open| open == &path) {
        open_files.push(path);
    }
}

fn trim_open_files(session: &mut Session) {
    let extra = session.surplus_open(&[]);
    session.open_files.retain(|open| !extra.contains(open));
}

fn dedupe_file_modes(modes: &mut Vec<FileMode>) {
    let mut seen = std::collections::HashSet::new();
    modes.reverse();
    modes.retain(|item| seen.insert(item.path.clone()));
    modes.reverse();
}

fn dedupe_carets(carets: &mut Vec<CaretPlace>) {
    let mut seen = std::collections::HashSet::new();
    carets.reverse();
    carets.retain(|place| seen.insert(place.path.clone()));
    carets.reverse();
}

pub fn config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("text_workspace");
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("text_workspace")
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn foreign_paths_do_not_wipe_session() {
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xcf\xf0\xe8.md"));
        let mut session = Session::default();
        session.pins = vec![bad.clone(), PathBuf::from("/notes")];
        session.active_pin = Some(1);
        session.open_files = vec![PathBuf::from("/a.md"), bad.clone()];
        session.recent_files = vec![bad.clone(), PathBuf::from("/b.md")];
        assert!(serde_json::to_string(&session).is_err());
        let clean = session.without_foreign_paths();
        let text = serde_json::to_string(&clean).unwrap();
        let back = Session::from_json(&text).unwrap();
        assert_eq!(back.pins, vec![PathBuf::from("/notes")]);
        assert_eq!(back.active_pin, Some(0));
        assert_eq!(back.open_files, vec![PathBuf::from("/a.md")]);
        assert_eq!(back.recent_files, vec![PathBuf::from("/b.md")]);
    }

    use super::*;

    #[test]
    fn missing_fields_use_defaults() {
        let session = Session::from_json("{}").unwrap();
        assert!(session.pins.is_empty());
        assert_eq!(session.zoom_pt, BASE_PT);
        assert_eq!(session.text_pt, BASE_PT);
        assert_eq!(session.theme, "Adwaita");
        assert_eq!(session.open_mode, ViewMode::Edit);
        assert_eq!(session.view_mode, ViewMode::Edit);
        assert_eq!(session.window_width, 1280);
        assert_eq!(session.window_height, 800);
        assert_eq!(session.pane_paths.len(), 2);
        assert_eq!(session.left_panel, "disk");
        assert_eq!(session.right_panel, "outline");
        assert!(session.carets.is_empty());
        assert!(session.pinned_files.is_empty());
        assert!(session.recent_files.is_empty());
        assert_eq!(session.open_limit, OPEN_LIMIT_DEFAULT);
        assert!(session.word_wrap);
        assert!(session.file_modes.is_empty());
        assert!(session.note_tag.is_none());
        assert_eq!(session.note_group, "flat");
        assert!(!session.note_tags_open);
        assert!(session.nav_open && session.nav_pinned);
        assert!(session.info_open && session.info_pinned);
        assert_eq!(
            session.left_order,
            ["open", "disk", "workspace", "notes", "history"]
        );
        assert_eq!(session.nav_width, 280);
        let session = Session::from_json(r#"{"word_wrap":true}"#).unwrap();
        assert!(session.word_wrap);
    }

    #[test]
    fn left_tab_order_survives_a_restart() {
        let mut session = Session::from_json("{}").unwrap();
        session.left_order = ["notes", "disk", "history", "open", "workspace"]
            .map(String::from)
            .to_vec();
        session.right_order = vec!["outline".to_string()];
        let text = serde_json::to_string(&session).unwrap();
        let back = Session::from_json(&text).unwrap();
        assert_eq!(
            back.left_order,
            ["notes", "disk", "history", "open", "workspace"]
        );
        assert_eq!(back.right_order[0], "outline");
        // Неизвестные вкладки отбрасываются, недостающие дописываются в конец.
        let back =
            Session::from_json(r#"{"left_tab_order":["история","history","notes"]}"#).unwrap();
        assert_eq!(
            back.left_order,
            ["history", "notes", "open", "disk", "workspace"]
        );
        // Порядок под старым ключом — не выбор пользователя, а умолчание старой версии.
        let old =
            Session::from_json(r#"{"left_order":["disk","workspace","notes","open","history"]}"#)
                .unwrap();
        assert_eq!(
            old.left_order,
            ["open", "disk", "workspace", "notes", "history"]
        );
    }

    #[test]
    fn history_page_is_kept() {
        let session = Session::from_json(r#"{"left_page":3}"#).unwrap();
        assert_eq!(session.left_panel, "history");
        // Номер вкладки теперь считается в порядке с панелью «Открытые» первой.
        assert_eq!(session.left_page, 4);
        let session = Session::from_json(r#"{"left_page":9}"#).unwrap();
        assert_eq!(session.left_panel, "disk");
        // «Открытые» снова отдельная панель слева.
        let session = Session::from_json(r#"{"left_panel":"open","left_page":0}"#).unwrap();
        assert_eq!(session.left_panel, "open");
        assert_eq!(session.left_page, 0);
    }

    #[test]
    fn unknown_mode_falls_back_to_edit() {
        let session = Session::from_json(
            r#"{"view_mode":"both","open_mode":"both","pane_layout":"vertical","source_first":false}"#,
        )
        .unwrap();
        assert_eq!(session.view_mode, ViewMode::Edit);
        assert_eq!(session.open_mode, ViewMode::Edit);
    }

    #[test]
    fn saved_render_opens_as_edit() {
        assert_eq!(ViewMode::parse("render"), ViewMode::Edit);
        assert_eq!(ViewMode::Edit.as_str(), "edit");
        let session = Session::from_json(r#"{"view_mode":"render","open_mode":"render"}"#).unwrap();
        assert_eq!(session.view_mode, ViewMode::Edit);
        assert_eq!(session.open_mode, ViewMode::Edit);
        let mut session = Session::default();
        session.remember_mode(PathBuf::from("/a.md"), ViewMode::Edit);
        assert_eq!(session.mode_of(Path::new("/a.md")), Some(ViewMode::Edit));
        let json = serde_json::to_string(&session).unwrap();
        assert!(json.contains("edit"));
        assert!(!json.contains("render"));
    }

    #[test]
    fn zoom_is_clamped_on_load() {
        let session = Session::from_json(r#"{"zoom_pt": 400}"#).unwrap();
        assert_eq!(session.zoom_pt, zoom::MAX_PT);
    }

    #[test]
    fn window_size_stays_above_the_minimum() {
        let session = Session::from_json(
            r#"{"window_width":100,"window_height":100,"nav_width":20,"info_width":4000}"#,
        )
        .unwrap();
        assert_eq!(session.window_width, MIN_WINDOW_WIDTH);
        assert_eq!(session.window_height, MIN_WINDOW_HEIGHT);
        assert_eq!(session.nav_width, 280);
        assert_eq!(session.info_width, 320);
    }

    #[test]
    fn caret_of_a_file_stays_with_that_file() {
        let mut carets = vec![CaretPlace {
            path: PathBuf::from("/a"),
            line: 4,
            column: 2,
        }];
        remember_caret(
            &mut carets,
            CaretPlace {
                path: PathBuf::from("/b"),
                line: 1,
                column: 0,
            },
        );
        remember_caret(
            &mut carets,
            CaretPlace {
                path: PathBuf::from("/a"),
                line: 9,
                column: 3,
            },
        );
        assert_eq!(carets.len(), 2);
        assert_eq!(carets[0].path, PathBuf::from("/b"));
        assert_eq!((carets[1].line, carets[1].column), (9, 3));
        // Хранятся двести последних; `/a` обновлялся недавно и остаётся.
        for index in 0..199 {
            let path = PathBuf::from(format!("/n{index}"));
            remember_caret(
                &mut carets,
                CaretPlace {
                    path,
                    line: 0,
                    column: 0,
                },
            );
        }
        assert_eq!(carets.len(), 200);
        assert_eq!(carets[0].path, PathBuf::from("/a"));
        let caret = |index: usize| CaretPlace {
            path: PathBuf::from(format!("/n{index}")),
            line: 0,
            column: 0,
        };
        let mut session = Session {
            carets: (0..500).map(caret).collect(),
            ..Session::default()
        };
        session.normalize();
        assert_eq!(session.carets.len(), 200);
        assert_eq!(session.carets[199].path, PathBuf::from("/n499"));
    }

    #[test]
    fn switching_an_open_file_keeps_its_place() {
        let mut files = vec![
            PathBuf::from("/a"),
            PathBuf::from("/b"),
            PathBuf::from("/c"),
        ];
        remember_open(&mut files, PathBuf::from("/a"));
        assert_eq!(
            files,
            vec![
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c")
            ]
        );
        remember_open(&mut files, PathBuf::from("/d"));
        assert_eq!(
            files,
            vec![
                PathBuf::from("/a"),
                PathBuf::from("/b"),
                PathBuf::from("/c"),
                PathBuf::from("/d")
            ]
        );
    }

    #[test]
    fn open_limit_defaults_and_drops_oldest() {
        let session = Session::from_json(r#"{"open_limit": 0}"#).unwrap();
        assert_eq!(session.open_limit, OPEN_LIMIT_MIN);
        let session = Session::from_json(r#"{"open_limit": 500}"#).unwrap();
        assert_eq!(session.open_limit, OPEN_LIMIT_MAX);
        let session = Session::from_json(
            r#"{"open_limit":2,"open_files":["/a","/b","/c"],"pane_paths":["/c",null]}"#,
        )
        .unwrap();
        assert_eq!(
            session.open_files,
            vec![PathBuf::from("/b"), PathBuf::from("/c")]
        );
    }

    #[test]
    fn each_file_keeps_its_view_mode() {
        let mut session = Session::default();
        session.remember_mode(PathBuf::from("/a.md"), ViewMode::Preview);
        session.remember_mode(PathBuf::from("/b.md"), ViewMode::Edit);
        session.remember_mode(PathBuf::from("/a.md"), ViewMode::Edit);
        assert_eq!(session.mode_of(Path::new("/a.md")), Some(ViewMode::Edit));
        assert_eq!(session.mode_of(Path::new("/b.md")), Some(ViewMode::Edit));
        assert_eq!(session.mode_of(Path::new("/c.md")), None);
        let session =
            Session::from_json(r#"{"open_files":["/a.md"],"view_mode":"preview"}"#).unwrap();
        assert_eq!(session.mode_of(Path::new("/a.md")), Some(ViewMode::Preview));
        let session =
            Session::from_json(r#"{"file_modes":[{"path":"/a.md","mode":"preview"}]}"#).unwrap();
        assert_eq!(session.mode_of(Path::new("/a.md")), Some(ViewMode::Preview));
        assert_eq!(session.mode_of(Path::new("/missing.md")), None);
    }

    #[test]
    fn metadata_error_keeps_the_open_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("verst_meta_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let live = dir.join("live.md");
        fs::write(&live, "текст").unwrap();
        let blocked = dir.join("blocked");
        fs::create_dir(&blocked).unwrap();
        let hidden = blocked.join("secret.md");
        fs::write(&hidden, "секрет").unwrap();
        let missing = dir.join("gone.md");
        let mut session = Session::default();
        session.pins.push(dir.clone());
        session.open_files = vec![live.clone(), hidden.clone(), missing.clone()];
        session.pane_paths[0] = Some(hidden.clone());
        session.recent_files.push(missing.clone());
        session.carets.push(CaretPlace {
            path: missing.clone(),
            line: 1,
            column: 0,
        });
        session.file_modes.push(FileMode {
            path: hidden.clone(),
            mode: ViewMode::Edit,
        });
        let mut perms = fs::metadata(&blocked).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&blocked, perms.clone()).unwrap();
        let sweep = session.sweep_missing();
        perms.set_mode(0o755);
        fs::set_permissions(&blocked, perms).unwrap();
        // Без прав на каталог файл не прочитать, но он не пропал.
        assert_eq!(sweep.files, vec![missing]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unmounted_folder_is_not_forgotten() {
        let dir = std::env::temp_dir().join(format!("verst_mount_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // Пустая точка монтирования и каталог, которого без диска нет вовсе.
        let mount = dir.join("общая");
        fs::create_dir_all(&mount).unwrap();
        fs::write(dir.join("рядом.md"), "текст").unwrap();
        let in_mount = mount.join("план.md");
        let deeper = mount.join("проект/план.md");
        let gone = dir.join("удалён.md");
        let pinned = dir.join("закреплён.md");
        let link = dir.join("ссылка.md");
        std::os::unix::fs::symlink(&in_mount, &link).unwrap();
        let session = Session {
            pins: vec![mount.join("проект"), dir.join("нет")],
            active_pin: Some(1),
            pinned_files: vec![in_mount.clone(), pinned.clone()],
            open_files: vec![in_mount, deeper, link, gone.clone()],
            recent_files: vec![gone.clone(), pinned],
            ..Session::default()
        };
        let sweep = session.sweep_missing();
        assert!(sweep.pins.is_empty());
        assert_eq!(sweep.files, vec![gone]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removed_pin_leaves_the_active_one() {
        let mut session = Session {
            pins: ["/a", "/b", "/c"].map(PathBuf::from).to_vec(),
            active_pin: Some(1),
            ..Session::default()
        };
        session.remove_pin(Path::new("/a"));
        assert_eq!(session.active_pin_path(), Some(Path::new("/b")));
        session.remove_pin(Path::new("/нет"));
        assert_eq!(session.active_pin_path(), Some(Path::new("/b")));
        session.remove_pin(Path::new("/b"));
        assert_eq!(session.active_pin_path(), Some(Path::new("/c")));
        session.remove_pin(Path::new("/c"));
        assert_eq!(session.active_pin, None);
    }

    #[test]
    fn surplus_closes_the_longest_unused() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut session = Session {
            open_files: paths(&["/a", "/b", "/c", "/d", "/e"]),
            recent_files: paths(&["/a", "/d", "/b", "/e"]),
            open_limit: 5,
            ..Session::default()
        };
        assert!(session.surplus_open(&[]).is_empty());
        session.open_limit = 2;
        assert_eq!(session.surplus_open(&[]), paths(&["/c", "/e", "/b"]));
        assert_eq!(
            session.surplus_open(&paths(&["/e"])),
            paths(&["/c", "/b", "/d"])
        );
        session.pane_paths[0] = Some(PathBuf::from("/c"));
        session.open_limit = 0;
        assert_eq!(
            session.surplus_open(&paths(&["/e"])),
            paths(&["/b", "/d", "/a"])
        );
        // При загрузке сессии лишние убираются по тому же правилу.
        session.open_limit = 3;
        session.normalize();
        assert_eq!(session.open_files, paths(&["/a", "/c", "/d"]));
    }

    #[test]
    fn unreadable_session_is_set_aside() {
        let dir = std::env::temp_dir().join(format!("verst_bad_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let bad = dir.join("session.json.bad");
        assert_eq!(Session::load_from(&path), Session::default());
        assert!(!bad.exists());
        for text in [&b"{\"theme\":\"\xcf\xf0\"}"[..], b"{\"theme\":"] {
            fs::write(&path, text).unwrap();
            assert_eq!(Session::load_from(&path), Session::default());
            assert!(!path.exists());
            assert_eq!(fs::read(&bad).unwrap(), text);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
