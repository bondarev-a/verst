use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{gio, glib};
use webkit6::prelude::{PolicyDecisionExt, WebViewExt};

use text_workspace::pictures::{prepare_images, LIGHT_SCHEME};
use text_workspace::session::ViewMode;
use text_workspace::{graph, index, kind, markdown, places, seams, session, zoom};

fn mode_dropdown_index(mode: ViewMode) -> u32 {
    match mode {
        ViewMode::Edit => 0,
        ViewMode::Preview => 1,
    }
}

fn mode_from_dropdown(index: u32) -> ViewMode {
    match index {
        1 => ViewMode::Preview,
        _ => ViewMode::Edit,
    }
}

/// Адрес каталога для относительных ссылок страницы. Без косой черты в конце
/// последняя часть пути считается файлом, и соседние картинки не находились.
fn folder_base_uri(folder: &Path) -> String {
    let uri = gio::File::for_path(folder).uri();
    format!("{}/", uri.trim_end_matches('/'))
}

/// Имя принтера «в файл» GTK переводит на язык системы.
fn file_printer_name() -> String {
    glib::dgettext(Some("gtk40"), "Print to File").to_string()
}

/// Отпечаток того, что показано в окне просмотра.
fn page_print(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut print = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut print);
    print.finish()
}

fn modified_time(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

fn print_page(html: &str) -> String {
    html.replace(
        "</head>",
        r#"<style>
  @page { margin: 16mm; }
  body { margin: 0; }
</style>
</head>"#,
    )
}

fn media_page(uri: &str, video: bool) -> String {
    let tag = if video { "video" } else { "audio" };
    let uri = uri.replace('&', "&amp;").replace('"', "&quot;");
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8">
<style>
  body {{ margin: 0; height: 100vh; display: flex; align-items: center; justify-content: center; }}
  {tag} {{ max-width: 100%; max-height: 100%; }}
</style>
</head>
<body><{tag} src="{uri}" controls></{tag}></body>
</html>"#
    )
}

/// Откуда перешли в «Просмотр». Если страницу не прокручивали, возврат в
/// редактор оставляет курсор и экран как были.
struct ModeFrom {
    path: PathBuf,
    /// Строка редактора на трети экрана.
    line: u32,
    /// Строка, которую страница сама называет стоящей на трети экрана.
    /// None — страница ещё не прокручена к месту.
    page: Option<u32>,
}

/// Высота списка тегов файла: около четырёх строк, дальше прокрутка.
const TAGS_HEIGHT: i32 = 190;

/// Содержимое бокового списка, по которому решается, перестраивать ли его.
#[derive(PartialEq)]
enum SideContent {
    Outline(Vec<markdown::Heading>),
    Links(Vec<PathBuf>, String),
    Tags(Vec<String>, Option<String>),
}

fn fill_outline(list: &gtk4::ListBox, headings: &[markdown::Heading]) {
    clear_list(list);
    if headings.is_empty() {
        let label = gtk4::Label::new(Some("Нет заголовков"));
        label.add_css_class("dim-label");
        label.set_halign(gtk4::Align::Start);
        label.set_margin_start(10);
        list.append(&label);
        return;
    }
    for heading in headings {
        let label = gtk4::Label::new(Some(&heading.text));
        label.set_halign(gtk4::Align::Start);
        label.set_hexpand(true);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        label.set_margin_start(8 + i32::from(heading.level.saturating_sub(1)) * 14);
        label.set_tooltip_text(Some(&heading.text));
        list.append(&label);
    }
}

/// Каталог для заголовка: домашний каталог как `~`.
fn short_dir(dir: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if let Ok(rest) = dir.strip_prefix(&home) {
            return if rest.as_os_str().is_empty() {
                "~".to_string()
            } else {
                format!("~/{}", rest.display())
            };
        }
    }
    dir.display().to_string()
}

fn fact_row(title: &str, value: &str) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    let name = gtk4::Label::new(Some(title));
    name.add_css_class("dim-label");
    name.set_halign(gtk4::Align::Start);
    name.set_width_chars(16);
    name.set_xalign(0.0);
    let shown = gtk4::Label::new(Some(value));
    shown.set_halign(gtk4::Align::Start);
    shown.set_hexpand(true);
    shown.set_selectable(true);
    shown.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    shown.set_tooltip_text(Some(value));
    row.append(&name);
    row.append(&shown);
    row
}

fn fill_path_rows(list: &gtk4::ListBox, files: &[PathBuf]) {
    for path in files {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        row.add_css_class("file-row");
        row.set_can_target(false);
        row.append(&file_icon(path));
        let label = gtk4::Label::new(Some(&file_label(path)));
        label.set_halign(gtk4::Align::Start);
        label.set_hexpand(true);
        label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        label.set_tooltip_text(Some(&path.display().to_string()));
        row.append(&label);
        list.append(&row);
    }
}

fn expand_typed_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    if trimmed == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let mut home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        home.push(rest);
        return home;
    }
    PathBuf::from(trimmed)
}

fn note_row(list: &gtk4::ListBox, text: &str) {
    let label = gtk4::Label::new(Some(text));
    label.set_halign(gtk4::Align::Start);
    label.set_margin_start(8);
    label.add_css_class("dim-label");
    list.append(&label);
}

mod ask;
mod files;
mod lists;
mod navigate;
mod notes;
mod pictures;
pub(crate) mod prof;
mod render;
mod settings;
mod support;

pub fn prof_mark_main() {
    prof::mark_main();
}
use lists::ListRows;
use render::{CellClip, RenderState};
use support::*;

pub(super) const AUTOSAVE_MS: u64 = 800;
pub(super) const SESSION_SAVE_MS: u64 = 3000;
pub(super) const PREVIEW_MS: u64 = 150;
/// Боковые панели при наборе обновляются после такой паузы.
pub(super) const SIDE_MS: u64 = 500;
pub(super) const MAX_OPEN_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const TREE_ATTRS: &str =
    "standard::name,standard::display-name,standard::file,standard::symbolic-icon,standard::type";
pub(super) const FOLDER_ATTRS: &str = "standard::name,standard::display-name,standard::file,standard::symbolic-icon,standard::type,standard::size,time::modified";
const APP_TITLE: &str = "Text Workspace";

struct BufferEntry {
    buffer: sourceview5::Buffer,
    dirty: bool,
    last_saved: String,
    acked_external: Option<String>,
    /// Путь, который видит обработчик правок. «Сохранить как» меняет его, не создавая буфер заново.
    identity: std::rc::Rc<std::cell::RefCell<PathBuf>>,
    /// Монитор хранится здесь: если его сбросить, наблюдение за файлом прекратится.
    _monitor: Option<gio::FileMonitor>,
    /// Файл удалён на диске другой программой. Автосохранение его не
    /// создаёт заново молча; Ctrl+S или закрытие с правками — создают.
    gone: bool,
    /// Обработчики курсора и правок для рендера уже подключены к этому буферу.
    render_hooked: bool,
    /// Растёт при каждой правке текста. Обработчик правок держит копию Rc.
    rev: Rc<Cell<u64>>,
    /// (rev, links_gen), с которыми ссылки и теги этого файла уже попали в индекс.
    links_synced: Option<(u64, u64)>,
    tags_synced: Option<(u64, u64)>,
    /// Исходящие ссылки, посчитанные при (rev, links_gen).
    outgoing_cache: Option<(u64, u64, Vec<PathBuf>)>,
}

pub(super) struct State {
    session: session::Session,
    view_mode: ViewMode,
    buffers: HashMap<PathBuf, BufferEntry>,
    index: index::LinkIndex,
    index_gen: u64,
    /// Граф ссылок другого запиненного каталога, не активного пина.
    scope_graph: Option<(PathBuf, index::LinkIndex)>,
    scope_building: Option<PathBuf>,
    loading: bool,
    dock_adjust: bool,
    /// Ширина разделителей при прошлом сдвиге. Если она другая, сдвиг сделало
    /// окно (сужение), а не пользователь, и ширину панели сохранять нельзя.
    main_total: i32,
    right_total: i32,
    /// Возврат панелей к сохранённой ширине уже запланирован.
    dock_restore: bool,
    /// Файл, по которому сейчас открыт диалог «изменён на диске».
    conflict: Option<PathBuf>,
    /// Файлы, изменённые на диске, пока диалог был открыт.
    conflict_queue: Vec<PathBuf>,
    autosave: HashMap<PathBuf, glib::SourceId>,
    session_save: Option<glib::SourceId>,
    gutter_installed: [bool; 2],
    graph: graph::GraphLayout,
    headings: Vec<markdown::Heading>,
    search_hits: Vec<index::SearchHit>,
    backlinks: Vec<PathBuf>,
    tag_query: Option<String>,
    nav: places::NavHistory,
    /// Каталог, выбранный щелчком в дереве. Пока пусто — каталог открытого файла.
    nav_dir: Option<PathBuf>,
    browsing: bool,
    mode_tick: u64,
    render: RenderState,
    lists: ListRows,
    /// Строка, на которую надо встать после открытия файла по ссылке.
    pending_jump: Option<u32>,
    pending_view_line: Option<u32>,
    /// Вход в раздел «Пространства» из кода не сбрасывает уже открытое дерево.
    keep_space_tree: bool,
    preview_tick: u64,
    /// Разобранные заметки: подпись и теги по пути, с mtime и размером файла.
    notes_cache: std::collections::HashMap<PathBuf, notes::NoteMeta>,
    /// Что сейчас нарисовано в панели заметок; при совпадении не пересобираем.
    notes_shown: Option<notes::NotesView>,
    /// Панель заметок не видна, а заметки менялись: обновить при показе.
    notes_stale: bool,
    /// Свёрнутые ветки дерева заметок (ключи вида «2026/11»).
    notes_collapsed: std::collections::HashSet<String>,
    /// Что показано в боковых списках (оглавление, ссылки, метки тегов).
    /// Пауза в наборе пересчитывает их, но перестраивать виджеты нужно, только
    /// если содержимое изменилось: при 200 ссылках это 25–35 мс на паузу.
    side_shown: std::collections::HashMap<&'static str, SideContent>,
    /// Адрес, который предпросмотр грузит сам (без фрагмента). Остальные
    /// переходы без клика — из содержимого страницы — запрещены.
    preview_expect: Option<String>,
    /// JavaScript, разрешённый текущей странице предпросмотра (только PDF).
    preview_js: bool,
    /// Флаг остановки текущего поиска по пространству.
    index_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    search_stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Строка, к которой прокрутить предпросмотр, когда страница загрузится
    /// (переход по ссылке на раздел в режиме «Просмотр»).
    preview_jump: Option<u32>,
    /// Страница заметки, которая сейчас в предпросмотре: файл и отпечаток
    /// содержимого. Та же страница второй раз не грузится.
    preview_page: Option<(PathBuf, u64)>,
    /// Страница передана WebKit, но прежняя ещё не сменилась.
    preview_loading: bool,
    /// Номер загрузки: отложенная загрузка с прежним номером отменена.
    preview_load: u64,
    /// Номер последней прокрутки страницы.
    scroll_tick: u64,
    /// Строка, на которой переключение режима оставило предпросмотр. Если
    /// страницу не прокручивали, курсор в редакторе остаётся на месте.
    mode_from: Option<ModeFrom>,
    /// Поле, где был фокус до открытия меню: команды правки относятся к нему.
    last_focus: glib::WeakRef<gtk4::Widget>,
    side_tick: u64,
    /// Растёт, когда меняется то, от чего зависят ссылки: индекс, граф
    /// чужого пина, активный пин. Кеши ссылок с другим значением устарели.
    links_gen: u64,
}

#[derive(Clone)]
struct Widgets {
    window: gtk4::ApplicationWindow,
    open_list: gtk4::ListBox,
    open_mode_dropdown: gtk4::DropDown,
    view_toggle: gtk4::Button,
    title_name: gtk4::Label,
    bar_zoom_spin: gtk4::SpinButton,
    bar_text_spin: gtk4::SpinButton,
    workspace_slot: gtk4::Box,
    history_list: gtk4::ListBox,
    notes_host: gtk4::Box,
    notes_tags: gtk4::FlowBox,
    notes_tags_fold: gtk4::Expander,
    notes_tags_scroll: gtk4::ScrolledWindow,
    notes_tags_all: gtk4::Button,
    notes_new: gtk4::Button,
    notes_menu: gtk4::MenuButton,
    notes_group_flat: gtk4::Button,
    notes_group_created: gtk4::Button,
    notes_group_modified: gtk4::Button,
    notes_group_tags: gtk4::Button,
    main_paned: gtk4::Paned,
    right_paned: gtk4::Paned,
    nav_pin: gtk4::ToggleButton,
    nav_fold: gtk4::Button,
    activity_bar: gtk4::Box,
    activity_buttons: Vec<gtk4::Button>,
    nav_expand: gtk4::Button,
    nav_rail: gtk4::Box,
    nav_rail_pin: gtk4::ToggleButton,
    info_pin: gtk4::ToggleButton,
    info_fold: gtk4::Button,
    info_expand: gtk4::Button,
    info_rail: gtk4::Box,
    info_rail_pin: gtk4::ToggleButton,
    doc_side: gtk4::Box,
    views: [sourceview5::View; 2],
    second_scroll: gtk4::ScrolledWindow,
    preview: webkit6::WebView,
    picture: gtk4::Picture,
    outline_list: gtk4::ListBox,
    file_facts: gtk4::Box,
    search_entry: gtk4::SearchEntry,
    search_list: gtk4::ListBox,
    backlink_list: gtk4::ListBox,
    incoming_list: gtk4::Box,
    outgoing_list: gtk4::Box,
    incoming_fold: gtk4::Expander,
    outgoing_fold: gtk4::Expander,
    link_head: gtk4::Box,
    link_caption: gtk4::Label,
    link_clear: gtk4::Button,
    tag_box: gtk4::FlowBox,
    tag_scroll: gtk4::ScrolledWindow,
    graph: gtk4::DrawingArea,
    left_notebook: gtk4::Notebook,
    right_notebook: gtk4::Notebook,
    menubar: gtk4::PopoverMenuBar,
    editor_paned: gtk4::Paned,
    disk_list: Rc<RefCell<Option<gtk4::ListView>>>,
    workspace_list: Rc<RefCell<Option<gtk4::ListView>>>,
    workspace_lists: Rc<RefCell<Vec<gtk4::ListView>>>,
    workspace_folds: Rc<RefCell<Vec<gtk4::Expander>>>,
    path_label: gtk4::Label,
    nav_path: gtk4::Entry,
    back_button: gtk4::Button,
    forward_button: gtk4::Button,
    doc_label: gtk4::Label,
    catalog_button: gtk4::Button,
    pin_file_button: gtk4::Button,
    find_bar: gtk4::Box,
    find_entry: gtk4::SearchEntry,
    content_stack: gtk4::Stack,
    folder_dir: gtk4::DirectoryList,
    folder_view: gtk4::ColumnView,
    folder_crumbs: gtk4::Box,
    folder_up: gtk4::Button,
    mode_button: gtk4::Button,
    editor_overlay: gtk4::Overlay,
    ask_chip: gtk4::Button,
    ask_popover: gtk4::Popover,
    ask_quote: gtk4::Label,
    ask_entry: gtk4::Entry,
    ask_send: gtk4::Button,
    ask_answer: gtk4::Label,
    ask_answer_scroll: gtk4::ScrolledWindow,
    ask_replace: gtk4::Button,
    ask_insert: gtk4::Button,
    ask_note: gtk4::Label,
    ask_log: gtk4::Box,
    ask_hold: Rc<RefCell<Option<ask::AskHold>>>,
    ask_seen: Rc<RefCell<Option<ask::Seen>>>,
    ask_frozen: Rc<Cell<bool>>,
    ask_hover: Rc<Cell<bool>>,
    ask_waiting: Rc<Cell<bool>>,
    ask_gen: Rc<Cell<u64>>,
    status: gtk4::Label,
    css: gtk4::CssProvider,
    text_css: gtk4::CssProvider,
    empty_buffer: sourceview5::Buffer,
    preferences: Rc<RefCell<Option<gtk4::Window>>>,
    zoom_spin: Rc<RefCell<Option<gtk4::SpinButton>>>,
    text_spin: Rc<RefCell<Option<gtk4::SpinButton>>>,
    open_mode_settings: Rc<RefCell<Option<gtk4::DropDown>>>,
    word_wrap_switch: Rc<RefCell<Option<gtk4::Switch>>>,
}

#[derive(Clone)]
struct Ctx {
    state: Rc<RefCell<State>>,
    widgets: Widgets,
}

thread_local! {
    static APP_CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
}

fn ensure_ctx(app: &gtk4::Application) -> Ctx {
    if let Some(ctx) = APP_CTX.with(|slot| slot.borrow().clone()) {
        return ctx;
    }
    let ctx = Ctx::new(app);
    ctx.restore();
    APP_CTX.with(|slot| *slot.borrow_mut() = Some(ctx.clone()));
    ctx
}

pub fn activate(app: &gtk4::Application) {
    let ctx = ensure_ctx(app);
    ctx.widgets.window.unminimize();
    ctx.widgets.window.present();
    prof::after_activate(&ctx);
}

/// Сессия хранит размер с большого монитора. Окно больше самого маленького
/// экрана композитор кладёт туда целиком, и на ноутбуке его не видно.
fn fitted_size(width: i32, height: i32) -> (i32, i32) {
    let Some(display) = gtk4::gdk::Display::default() else {
        return (width, height);
    };
    let monitors = display.monitors();
    let mut limit_w = i32::MAX;
    let mut limit_h = i32::MAX;
    for index in 0..monitors.n_items() {
        let Some(monitor) = monitors
            .item(index)
            .and_then(|item| item.downcast::<gtk4::gdk::Monitor>().ok())
        else {
            continue;
        };
        let geo = monitor.geometry();
        if geo.width() > 0 && geo.height() > 0 {
            limit_w = limit_w.min(geo.width());
            limit_h = limit_h.min(geo.height());
        }
    }
    if limit_w == i32::MAX {
        return (width, height);
    }
    let limit_w = (limit_w - 80).max(session::MIN_WINDOW_WIDTH);
    let limit_h = (limit_h - 120).max(session::MIN_WINDOW_HEIGHT);
    (
        width.clamp(session::MIN_WINDOW_WIDTH, limit_w),
        height.clamp(session::MIN_WINDOW_HEIGHT, limit_h),
    )
}

pub fn open_files(app: &gtk4::Application, files: &[gio::File], _hint: &str) {
    let ctx = ensure_ctx(app);
    ctx.widgets.window.unminimize();
    ctx.widgets.window.present();
    let mut opened = false;
    for file in files {
        let Some(path) = file.path() else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        ctx.go(path, None);
        opened = true;
    }
    if !opened {
        ctx.set_status("Не удалось открыть файл");
    }
}

impl Ctx {
    fn new(app: &gtk4::Application) -> Self {
        let _prof = crate::ui::prof::span("new");
        let session = session::Session::load();
        let empty_buffer = sourceview5::Buffer::new(None);
        empty_buffer.set_enable_undo(true);
        let views = [make_view(&empty_buffer), make_view(&empty_buffer)];
        let workspace_slot = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let history_list = gtk4::ListBox::new();
        history_list.add_css_class("navigation-sidebar");
        history_list.add_css_class("file-list");
        let files_caption = gtk4::Label::new(Some("Файлы"));
        files_caption.add_css_class("dim-label");
        files_caption.add_css_class("side-caption");
        files_caption.set_halign(gtk4::Align::Start);
        let requests_caption = gtk4::Label::new(Some("Запросы"));
        requests_caption.add_css_class("dim-label");
        requests_caption.add_css_class("side-caption");
        requests_caption.set_halign(gtk4::Align::Start);
        let ask_log = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let history_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        history_page.append(&files_caption);
        history_page.append(&scrolled(&history_list));
        history_page.append(&requests_caption);
        history_page.append(&scrolled(&ask_log));
        workspace_slot.set_vexpand(true);
        let disk_placeholder = gtk4::Label::new(Some("Проводник"));
        let notes_new = gtk4::Button::with_label("Новая заметка");
        notes_new.add_css_class("suggested-action");
        notes_new.set_hexpand(true);
        notes_new.set_tooltip_text(Some(
            "Создать заметку в личном каталоге. Теги пишутся в тексте как #тема",
        ));
        let notes_group_flat = gtk4::Button::with_label("Без группировки");
        let notes_group_created = gtk4::Button::with_label("По дате создания");
        let notes_group_modified = gtk4::Button::with_label("По дате изменения");
        let notes_group_tags = gtk4::Button::with_label("По тегам");
        for button in [
            &notes_group_flat,
            &notes_group_created,
            &notes_group_modified,
            &notes_group_tags,
        ] {
            button.set_halign(gtk4::Align::Fill);
        }
        let group_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        group_box.set_margin_top(6);
        group_box.set_margin_bottom(6);
        group_box.set_margin_start(6);
        group_box.set_margin_end(6);
        group_box.append(&notes_group_flat);
        group_box.append(&notes_group_created);
        group_box.append(&notes_group_modified);
        group_box.append(&notes_group_tags);
        let group_popover = gtk4::Popover::new();
        group_popover.add_css_class("verst-popover");
        group_popover.set_child(Some(&group_box));
        let notes_menu = gtk4::MenuButton::new();
        notes_menu.set_icon_name("view-list-symbolic");
        notes_menu.set_label("Группировка");
        notes_menu.add_css_class("flat");
        notes_menu.set_tooltip_text(Some("Группировка заметок"));
        notes_menu.set_popover(Some(&group_popover));
        let notes_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        notes_bar.add_css_class("notes-bar");
        notes_bar.append(&notes_new);
        notes_bar.append(&notes_menu);
        let notes_hint = gtk4::Label::new(Some("Личные, пока не перенесены в пространство"));
        notes_hint.add_css_class("dim-label");
        notes_hint.add_css_class("side-caption");
        notes_hint.set_halign(gtk4::Align::Start);
        notes_hint.set_wrap(true);
        let notes_tags = gtk4::FlowBox::new();
        notes_tags.set_selection_mode(gtk4::SelectionMode::None);
        notes_tags.set_homogeneous(false);
        notes_tags.set_column_spacing(4);
        notes_tags.set_row_spacing(4);
        notes_tags.set_margin_start(8);
        notes_tags.set_margin_end(8);
        notes_tags.set_margin_top(4);
        notes_tags.set_margin_bottom(4);
        let notes_tags_scroll = gtk4::ScrolledWindow::new();
        notes_tags_scroll.set_child(Some(&notes_tags));
        notes_tags_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        notes_tags_scroll.set_propagate_natural_height(true);
        notes_tags_scroll.set_max_content_height(3 * 36);
        notes_tags_scroll.set_hexpand(true);
        let notes_tags_all = gtk4::Button::with_label("Все теги");
        notes_tags_all.add_css_class("flat");
        notes_tags_all.set_halign(gtk4::Align::Start);
        notes_tags_all.set_margin_start(8);
        notes_tags_all.set_margin_bottom(4);
        notes_tags_all.set_visible(false);
        notes_tags_all.set_tooltip_text(Some("Показать все теги, не больше пяти строк"));
        let notes_tags_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        notes_tags_box.append(&notes_tags_scroll);
        notes_tags_box.append(&notes_tags_all);
        let notes_tags_fold = gtk4::Expander::new(Some("Теги"));
        notes_tags_fold.set_expanded(session.note_tags_open);
        notes_tags_fold.set_hexpand(true);
        notes_tags_fold.set_margin_start(8);
        notes_tags_fold.set_margin_end(8);
        notes_tags_fold.set_margin_top(4);
        notes_tags_fold.set_visible(false);
        notes_tags_fold.set_child(Some(&notes_tags_box));
        let notes_host = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        notes_host.set_margin_top(4);
        let notes_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        notes_page.add_css_class("notes-page");
        notes_page.append(&notes_bar);
        notes_page.append(&notes_hint);
        notes_page.append(&notes_tags_fold);
        notes_page.append(&scrolled(&notes_host));
        // «Открытые файлы» — отдельная панель слева вместо полосы над окном.
        let open_list = gtk4::ListBox::new();
        open_list.add_css_class("navigation-sidebar");
        open_list.add_css_class("file-list");
        open_list.set_selection_mode(gtk4::SelectionMode::Single);
        let left = notebook_for(
            seams::PanelSide::Left,
            &[
                ("open", scrolled(&open_list).upcast()),
                ("disk", disk_placeholder.upcast()),
                ("workspace", workspace_slot.clone().upcast()),
                ("notes", notes_page.upcast()),
                ("history", history_page.upcast()),
            ],
        );
        left.set_width_request(session::NAV_MIN_WIDTH);
        left.add_css_class("sidebar-notebook");
        left.set_show_tabs(false);
        let nav_pin = dock_pin("Закрепить навигацию. Без булавки она схлопывается сама");
        let nav_fold = dock_icon("pan-start-symbolic", "Свернуть навигацию");
        nav_pin.add_css_class("activity-tool");
        nav_fold.add_css_class("activity-tool");
        nav_pin.set_focus_on_click(false);
        nav_fold.set_focus_on_click(false);
        if let Some(image) = nav_pin.child().and_downcast::<gtk4::Image>() {
            image.set_pixel_size(18);
            image.set_can_target(false);
        }
        if let Some(image) = nav_fold.child().and_downcast::<gtk4::Image>() {
            image.set_pixel_size(18);
            image.set_can_target(false);
        }
        let activity_icons = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let mut activity_buttons = Vec::new();
        for id in &session.left_order {
            let Some(spec) = seams::panels()
                .iter()
                .find(|panel| panel.side == seams::PanelSide::Left && panel.id == id.as_str())
            else {
                continue;
            };
            let button = activity_icon(
                spec.id,
                seams::panel_hint(spec.id),
                seams::panel_icon(spec.id),
            );
            activity_icons.append(&button);
            activity_buttons.push(button);
        }
        let activity_spacer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        activity_spacer.set_vexpand(true);
        let activity_bar = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        activity_bar.add_css_class("activity-bar");
        activity_bar.set_width_request(session::ACTIVITY_WIDTH);
        activity_bar.append(&activity_icons);
        activity_bar.append(&activity_spacer);
        activity_bar.append(&nav_pin);
        activity_bar.append(&nav_fold);
        let (nav_rail, nav_expand, nav_rail_pin) = dock_rail(
            "pan-end-symbolic",
            "Показать навигацию",
            "Закрепить навигацию. Без булавки она схлопывается сама",
        );
        let left_shell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        left.set_hexpand(true);
        left.set_vexpand(true);
        left_shell.set_overflow(gtk4::Overflow::Hidden);
        let nav_path = gtk4::Entry::new();
        nav_path.add_css_class("path-label");
        nav_path.add_css_class("nav-path");
        nav_path.set_hexpand(true);
        nav_path.set_placeholder_text(Some("Путь к каталогу"));
        nav_path.set_visible(false);
        let nav_column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        nav_column.set_hexpand(true);
        nav_column.set_vexpand(true);
        nav_column.append(&nav_path);
        nav_column.append(&left);
        left_shell.append(&activity_bar);
        left_shell.append(&nav_column);

        let scroll1 = scrolled(&views[0]);
        scroll1.set_width_request(420);
        let second_scroll = scrolled(&views[1]);
        second_scroll.set_visible(false);
        let editors = gtk4::Paned::new(gtk4::Orientation::Vertical);
        editors.set_start_child(Some(&caption("Исходник", &scroll1)));
        let second_caption = caption("Вторая панель", &second_scroll);
        second_caption.set_visible(false);
        editors.set_end_child(Some(&second_caption));
        editors.set_resize_start_child(true);
        editors.set_resize_end_child(true);
        editors.set_shrink_start_child(false);
        editors.set_shrink_end_child(true);
        editors.set_position(10_000);
        editors.set_vexpand(true);

        let preview = offline_web_view();
        if let Some(context) = preview.web_context() {
            context.register_uri_scheme(LIGHT_SCHEME, pictures::serve_light);
            // Кэш страниц «назад/вперёд» приложению не нужен и держит память.
            context.set_cache_model(webkit6::CacheModel::DocumentViewer);
        }
        let settings = webkit6::Settings::new();
        settings.set_enable_javascript(false);
        settings.set_enable_javascript_markup(false);
        settings.set_allow_file_access_from_file_urls(false);
        settings.set_allow_universal_access_from_file_urls(false);
        settings.set_enable_hyperlink_auditing(false);
        settings.set_auto_load_images(true);
        settings.set_enable_media(true);
        settings.set_media_playback_requires_user_gesture(true);
        preview.set_settings(&settings);
        preview.set_hexpand(true);
        preview.set_vexpand(true);
        preview.set_width_request(280);

        let outline_list = gtk4::ListBox::new();
        outline_list.add_css_class("navigation-sidebar");
        outline_list.set_activate_on_single_click(true);
        let search_entry = gtk4::SearchEntry::new();
        search_entry.set_placeholder_text(Some("Поиск в запиненном каталоге"));
        let search_list = gtk4::ListBox::new();
        let search_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        search_box.add_css_class("side-search");
        search_box.append(&search_entry);
        search_box.append(&scrolled(&search_list));
        let backlink_list = gtk4::ListBox::new();
        backlink_list.set_visible(false);
        let incoming_list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let outgoing_list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let incoming_fold = gtk4::Expander::new(Some("Входящие"));
        incoming_fold.set_expanded(true);
        incoming_fold.set_hexpand(true);
        incoming_fold.set_child(Some(&incoming_list));
        let outgoing_fold = gtk4::Expander::new(Some("Исходящие"));
        outgoing_fold.set_expanded(true);
        outgoing_fold.set_hexpand(true);
        outgoing_fold.set_child(Some(&outgoing_list));
        let link_caption = gtk4::Label::new(Some("Тег"));
        link_caption.add_css_class("side-caption");
        link_caption.set_halign(gtk4::Align::Start);
        link_caption.set_hexpand(true);
        let link_clear = gtk4::Button::with_label("К ссылкам");
        link_clear.add_css_class("flat");
        link_clear.set_visible(false);
        let link_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        link_head.set_visible(false);
        link_head.append(&link_caption);
        link_head.append(&link_clear);
        let backlink_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        backlink_page.add_css_class("links-page");
        backlink_page.append(&link_head);
        backlink_page.append(&backlink_list);
        backlink_page.append(&incoming_fold);
        backlink_page.append(&outgoing_fold);
        let graph_area = gtk4::DrawingArea::new();
        graph_area.set_hexpand(true);
        graph_area.set_vexpand(true);
        graph_area.set_content_width(280);
        // Это минимум: на вкладке граф занимает всю высоту. Больше нельзя,
        // скрытая вкладка отнимала бы место у тегов файла.
        graph_area.set_content_height(160);
        let right = notebook_for(
            seams::PanelSide::Right,
            &[
                ("outline", scrolled(&outline_list).upcast()),
                ("search", search_box.upcast()),
                ("backlinks", scrolled(&backlink_page).upcast()),
                ("graph", graph_area.clone().upcast()),
            ],
        );
        right.set_width_request(220);
        right.set_hexpand(true);
        right.set_vexpand(true);
        right.add_css_class("sidebar-notebook");
        tip_tab(&right, 0, "Заголовки открытого файла");
        tip_tab(&right, 1, "Поиск по запиненному пространству");
        tip_tab(
            &right,
            2,
            "Входящие и исходящие ссылки, файлы с выбранным тегом",
        );
        tip_tab(&right, 3, "Связи открытого файла внутри пространства");
        let doc_kicker = gtk4::Label::new(Some("О файле"));
        doc_kicker.add_css_class("dim-label");
        doc_kicker.set_halign(gtk4::Align::Start);
        doc_kicker.set_hexpand(true);
        doc_kicker.set_margin_start(10);
        let info_pin = dock_pin("Закрепить сведения о файле. Без булавки они схлопываются сами");
        let info_fold = dock_icon("pan-end-symbolic", "Свернуть сведения о файле");
        let doc_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        doc_head.set_margin_top(4);
        doc_head.append(&doc_kicker);
        doc_head.append(&info_pin);
        doc_head.append(&info_fold);
        let doc_label = gtk4::Label::new(Some("Файл не открыт"));
        doc_label.add_css_class("heading");
        doc_label.set_halign(gtk4::Align::Start);
        doc_label.set_margin_start(10);
        doc_label.set_margin_bottom(4);
        doc_label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        let tag_box = gtk4::FlowBox::new();
        tag_box.set_selection_mode(gtk4::SelectionMode::None);
        tag_box.set_homogeneous(false);
        tag_box.set_max_children_per_line(8);
        tag_box.set_column_spacing(4);
        tag_box.set_row_spacing(4);
        tag_box.set_margin_start(8);
        tag_box.set_margin_end(8);
        tag_box.set_margin_bottom(4);
        // Без предела сотня тегов растягивала панель, а с ней и всё окно.
        let tag_scroll = gtk4::ScrolledWindow::new();
        tag_scroll.set_child(Some(&tag_box));
        tag_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        tag_scroll.set_propagate_natural_height(true);
        tag_scroll.set_max_content_height(TAGS_HEIGHT);
        // Полоса рядом с тегами, а не поверх них: видно, что список длиннее.
        tag_scroll.set_overlay_scrolling(false);
        tag_scroll.set_visible(false);
        let file_facts = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        file_facts.add_css_class("file-facts");
        file_facts.set_hexpand(true);
        let doc_side = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        doc_side.add_css_class("doc-side");
        doc_side.set_vexpand(true);
        doc_side.set_hexpand(false);
        doc_side.append(&doc_head);
        doc_side.append(&doc_label);
        doc_side.append(&tag_scroll);
        doc_side.append(&file_facts);
        doc_side.append(&right);
        search_list.add_css_class("navigation-sidebar");
        search_list.add_css_class("file-list");
        backlink_list.add_css_class("navigation-sidebar");
        backlink_list.add_css_class("file-list");
        backlink_list.set_activate_on_single_click(true);

        let find_entry = gtk4::SearchEntry::new();
        find_entry.set_placeholder_text(Some("Найти в файле"));
        find_entry.set_hexpand(true);
        let find_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        find_bar.add_css_class("findbar");
        find_bar.set_visible(false);
        find_bar.append(&find_entry);
        let edit_column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        edit_column.append(&find_bar);
        edit_column.append(&editors);
        let content_stack = gtk4::Stack::new();
        content_stack.set_hexpand(true);
        content_stack.set_vexpand(true);
        content_stack.add_named(&edit_column, Some("edit"));
        content_stack.add_named(&preview, Some("preview"));
        let picture = gtk4::Picture::new();
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk4::ContentFit::Contain);
        content_stack.add_named(&picture, Some("picture"));
        let folder_dir = gtk4::DirectoryList::new(Some(FOLDER_ATTRS), None::<&gio::File>);
        folder_dir.set_monitored(true);
        let folder_view = folder_columns(&folder_dir);
        let folder_up = gtk4::Button::from_icon_name("go-up-symbolic");
        folder_up.add_css_class("flat");
        folder_up.set_tooltip_text(Some("Вверх"));
        folder_up.set_sensitive(false);
        let folder_crumbs = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        folder_crumbs.set_halign(gtk4::Align::Start);
        let crumbs_scroll = gtk4::ScrolledWindow::new();
        crumbs_scroll.set_child(Some(&folder_crumbs));
        crumbs_scroll.set_hexpand(true);
        crumbs_scroll.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Never);
        crumbs_scroll.set_propagate_natural_height(true);
        let folder_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        folder_bar.add_css_class("explorer-bar");
        folder_bar.append(&folder_up);
        folder_bar.append(&crumbs_scroll);
        let folder_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        folder_page.add_css_class("explorer");
        folder_page.append(&folder_bar);
        folder_page.append(&scrolled(&folder_view));
        content_stack.add_named(&folder_page, Some("folder"));
        let mode_button = gtk4::Button::from_icon_name("view-reveal-symbolic");
        mode_button.add_css_class("osd");
        mode_button.add_css_class("circular");
        mode_button.add_css_class("mode-toggle");
        mode_button.set_halign(gtk4::Align::End);
        mode_button.set_valign(gtk4::Align::Start);
        mode_button.set_margin_top(8);
        mode_button.set_margin_end(8);
        mode_button.set_can_focus(false);
        mode_button.set_tooltip_text(Some("Вернуться к файлу"));
        mode_button.set_visible(false);
        if let Some(image) = mode_button
            .child()
            .and_then(|child| child.downcast::<gtk4::Image>().ok())
        {
            image.set_pixel_size(20);
        }
        let (info_rail, info_expand, info_rail_pin) = dock_rail(
            "pan-start-symbolic",
            "Показать сведения о файле",
            "Закрепить сведения о файле. Без булавки они схлопываются сами",
        );
        let info_shell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        doc_side.set_hexpand(false);
        info_shell.set_hexpand(false);
        info_shell.append(&doc_side);
        info_shell.append(&info_rail);
        let ask = ask::build_ask();
        let content = gtk4::Overlay::new();
        content.set_child(Some(&content_stack));
        content.add_overlay(&mode_button);
        content.add_overlay(&ask.chip);
        let editor_overlay = content.clone();
        content.set_hexpand(true);
        content.set_vexpand(true);

        let main = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        let right_paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        right_paned.set_start_child(Some(&content));
        right_paned.set_end_child(Some(&info_shell));
        right_paned.set_resize_start_child(true);
        right_paned.set_resize_end_child(false);
        right_paned.set_shrink_start_child(false);
        right_paned.set_shrink_end_child(false);
        right_paned.set_overflow(gtk4::Overflow::Hidden);
        main.set_start_child(Some(&left_shell));
        main.set_end_child(Some(&right_paned));
        main.set_position(280);
        // При изменении окна ширину меняет только центр. Боковые панели
        // держат свою ширину: раньше они делили прибавку с центром, а при
        // сужении отдавали больше (центр упирался в минимум) и расползались.
        main.set_resize_start_child(false);
        main.set_resize_end_child(true);
        main.set_shrink_start_child(false);
        main.set_shrink_end_child(false);
        main.set_overflow(gtk4::Overflow::Hidden);
        main.add_css_class("workspace-main");

        // Вид файла переключает кнопка в заголовке. Выпадающий список остаётся
        // моделью выбора, но на экран не выводится.
        let open_mode_dropdown = gtk4::DropDown::from_strings(&["Редактирование", "Просмотр"]);
        open_mode_dropdown.set_selected(mode_dropdown_index(session.open_mode));
        let view_toggle = gtk4::Button::from_icon_name("view-reveal-symbolic");
        view_toggle.add_css_class("flat");
        view_toggle.set_tooltip_text(Some("Просмотр (Ctrl+E)"));
        let bar_zoom_spin =
            zoom_bar_spin(session.zoom_pt, "Масштаб окна. Клавиши Ctrl++ и Ctrl+−.");
        let bar_text_spin = zoom_bar_spin(
            session.text_pt,
            "Масштаб текста. Клавиши Ctrl+Shift++ и Ctrl+Shift+−.",
        );
        // Масштаб окна и текста — в поповере кнопки «Aa».
        let zoom_grid = gtk4::Grid::new();
        zoom_grid.set_row_spacing(6);
        zoom_grid.set_column_spacing(8);
        zoom_grid.set_margin_top(6);
        zoom_grid.set_margin_bottom(6);
        zoom_grid.set_margin_start(6);
        zoom_grid.set_margin_end(6);
        let zoom_window_label = gtk4::Label::new(Some("Окно"));
        zoom_window_label.set_halign(gtk4::Align::Start);
        let zoom_text_label = gtk4::Label::new(Some("Текст"));
        zoom_text_label.set_halign(gtk4::Align::Start);
        zoom_grid.attach(&zoom_window_label, 0, 0, 1, 1);
        zoom_grid.attach(&bar_zoom_spin, 1, 0, 1, 1);
        zoom_grid.attach(&zoom_text_label, 0, 1, 1, 1);
        zoom_grid.attach(&bar_text_spin, 1, 1, 1, 1);
        let zoom_popover = gtk4::Popover::new();
        zoom_popover.set_child(Some(&zoom_grid));
        let zoom_button = gtk4::MenuButton::new();
        zoom_button.set_label("Aa");
        zoom_button.add_css_class("flat");
        zoom_button.set_popover(Some(&zoom_popover));
        zoom_button.set_tooltip_text(Some("Масштаб окна и текста"));
        // Имя файла и путь — заголовок окна.
        let title_name = gtk4::Label::new(Some(APP_TITLE));
        title_name.add_css_class("title");
        title_name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        title_name.set_max_width_chars(36);
        let path_label = gtk4::Label::new(None);
        path_label.set_ellipsize(gtk4::pango::EllipsizeMode::Start);
        path_label.set_max_width_chars(48);
        path_label.add_css_class("dim-label");
        path_label.add_css_class("title-path");
        let title_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        title_box.append(&title_name);
        title_box.append(&path_label);
        let back_button = gtk4::Button::from_icon_name("go-previous-symbolic");
        back_button.add_css_class("flat");
        back_button.set_tooltip_text(Some("Назад: файл, ссылка или каталог"));
        back_button.set_sensitive(false);
        let forward_button = gtk4::Button::from_icon_name("go-next-symbolic");
        forward_button.add_css_class("flat");
        forward_button.set_tooltip_text(Some("Вперёд по тем же переходам"));
        forward_button.set_sensitive(false);
        let pin_file_button = gtk4::Button::from_icon_name("view-pin-symbolic");
        pin_file_button.add_css_class("flat");
        pin_file_button.set_tooltip_text(Some("Закрепить открытый файл"));
        pin_file_button.set_sensitive(false);
        let catalog_button = gtk4::Button::from_icon_name("folder-open-symbolic");
        catalog_button.add_css_class("flat");
        catalog_button.set_tooltip_text(Some("Каталог открытого файла"));
        let status = gtk4::Label::new(Some(""));
        status.set_halign(gtk4::Align::Start);
        status.add_css_class("dim-label");
        status.add_css_class("statusbar");

        let menubar = gtk4::PopoverMenuBar::from_model(None::<&gio::MenuModel>);
        let file_column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        file_column.set_hexpand(true);
        file_column.set_vexpand(true);
        right_paned.set_start_child(None::<&gtk4::Widget>);
        file_column.append(&content);
        right_paned.set_start_child(Some(&file_column));
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&main);
        root.append(&status);

        // Одна строка: меню, переходы, имя файла с путём, кнопки файла.
        let header = gtk4::HeaderBar::new();
        header.pack_start(&menubar);
        header.pack_start(&back_button);
        header.pack_start(&forward_button);
        header.set_title_widget(Some(&title_box));
        header.pack_end(&zoom_button);
        header.pack_end(&catalog_button);
        header.pack_end(&pin_file_button);
        header.pack_end(&view_toggle);
        let (window_width, window_height) =
            fitted_size(session.window_width, session.window_height);
        let window = gtk4::ApplicationWindow::builder()
            .application(app)
            .title(APP_TITLE)
            .default_width(window_width)
            .default_height(window_height)
            .child(&root)
            .titlebar(&header)
            .show_menubar(false) // меню «Файл / Правка / Вид» стоит в заголовке окна
            .build();
        window.add_css_class("verst");
        window.set_size_request(session::MIN_WINDOW_WIDTH, session::MIN_WINDOW_HEIGHT);
        publish_window_icon(&window);

        let css = gtk4::CssProvider::new();
        gtk4::style_context_add_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&window),
            &css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let text_css = gtk4::CssProvider::new();
        gtk4::style_context_add_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&window),
            &text_css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let mode_css = gtk4::CssProvider::new();
        mode_css.load_from_string(CHROME_CSS);
        gtk4::style_context_add_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&window),
            &mode_css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let table_css = gtk4::CssProvider::new();
        table_css.load_from_string(TABLE_CELL_CSS);
        gtk4::style_context_add_provider_for_display(
            &gtk4::prelude::WidgetExt::display(&window),
            &table_css,
            gtk4::STYLE_PROVIDER_PRIORITY_USER,
        );

        let widgets = Widgets {
            window,
            open_list,
            open_mode_dropdown,
            view_toggle,
            title_name,
            bar_zoom_spin,
            bar_text_spin,
            workspace_slot,
            history_list,
            notes_host,
            notes_tags,
            notes_tags_fold,
            notes_tags_scroll,
            notes_tags_all,
            notes_new,
            notes_menu,
            notes_group_flat,
            notes_group_created,
            notes_group_modified,
            notes_group_tags,
            main_paned: main,
            right_paned,
            nav_pin,
            nav_fold,
            activity_bar,
            activity_buttons,
            nav_expand,
            nav_rail,
            nav_rail_pin,
            info_pin,
            info_fold,
            info_expand,
            info_rail,
            info_rail_pin,
            doc_side,
            views,
            second_scroll,
            preview,
            picture,
            outline_list,
            file_facts,
            search_entry,
            search_list,
            backlink_list,
            incoming_list,
            outgoing_list,
            incoming_fold,
            outgoing_fold,
            link_head,
            link_caption,
            link_clear,
            tag_box,
            tag_scroll,
            graph: graph_area,
            left_notebook: left,
            right_notebook: right,
            menubar,
            editor_paned: editors,
            disk_list: Rc::new(RefCell::new(None)),
            workspace_list: Rc::new(RefCell::new(None)),
            workspace_lists: Rc::new(RefCell::new(Vec::new())),
            workspace_folds: Rc::new(RefCell::new(Vec::new())),
            path_label,
            nav_path,
            back_button,
            forward_button,
            doc_label,
            catalog_button,
            pin_file_button,
            find_bar,
            find_entry,
            content_stack,
            folder_dir,
            folder_view,
            folder_crumbs,
            folder_up,
            mode_button,
            editor_overlay,
            ask_chip: ask.chip,
            ask_popover: ask.popover,
            ask_quote: ask.quote,
            ask_entry: ask.entry,
            ask_send: ask.send,
            ask_answer: ask.answer,
            ask_answer_scroll: ask.answer_scroll,
            ask_replace: ask.replace,
            ask_insert: ask.insert,
            ask_note: ask.note,
            ask_log,
            ask_hold: ask.hold,
            ask_seen: ask.seen,
            ask_frozen: ask.frozen,
            ask_hover: ask.hover,
            ask_waiting: ask.waiting,
            ask_gen: ask.generation,
            status,
            css,
            text_css,
            empty_buffer,
            preferences: Rc::new(RefCell::new(None)),
            zoom_spin: Rc::new(RefCell::new(None)),
            text_spin: Rc::new(RefCell::new(None)),
            open_mode_settings: Rc::new(RefCell::new(None)),
            word_wrap_switch: Rc::new(RefCell::new(None)),
        };
        let ctx = Ctx {
            state: Rc::new(RefCell::new(State {
                view_mode: session.view_mode,
                session,
                buffers: HashMap::new(),
                index: index::LinkIndex::default(),
                index_gen: 0,
                scope_graph: None,
                scope_building: None,
                loading: false,
                dock_adjust: false,
                main_total: 0,
                right_total: 0,
                dock_restore: false,
                conflict: None,
                conflict_queue: Vec::new(),
                autosave: HashMap::new(),
                session_save: None,
                gutter_installed: [false, false],
                graph: graph::GraphLayout {
                    nodes: Vec::new(),
                    edges: Vec::new(),
                },
                headings: Vec::new(),
                search_hits: Vec::new(),
                backlinks: Vec::new(),
                tag_query: None,
                nav: places::NavHistory::default(),
                nav_dir: None,
                browsing: false,
                mode_tick: 0,
                render: RenderState::default(),
                lists: ListRows::default(),
                pending_jump: None,
                pending_view_line: None,
                keep_space_tree: false,
                preview_tick: 0,
                notes_cache: Default::default(),
                notes_shown: None,
                notes_stale: false,
                notes_collapsed: Default::default(),
                side_shown: Default::default(),
                preview_expect: None,
                preview_js: false,
                index_stop: None,
                search_stop: None,
                preview_jump: None,
                preview_page: None,
                preview_loading: false,
                preview_load: 0,
                scroll_tick: 0,
                mode_from: None,
                last_focus: glib::WeakRef::new(),
                side_tick: 0,
                links_gen: 0,
            })),
            widgets,
        };
        ctx.install_actions(app);
        ctx.bind();
        ctx.install_ask_watch();
        ctx.mount_disk();
        ctx.rebuild_pins();
        ctx.mount_workspace();
        ctx.apply_scheme(&ctx.widgets.empty_buffer);
        ctx
    }

    fn install_actions(&self, app: &gtk4::Application) {
        let menu = gio::Menu::new();
        let mut sections: Vec<&str> = Vec::new();
        for command in seams::commands() {
            if !sections.contains(&command.section) {
                sections.push(command.section);
            }
        }
        for section in sections {
            let submenu = gio::Menu::new();
            for command in seams::commands()
                .iter()
                .filter(|item| item.section == section)
            {
                submenu.append(Some(command.title), Some(&format!("app.{}", command.id)));
            }
            menu.append_submenu(Some(section), &submenu);
        }
        app.set_menubar(Some(&menu));
        self.widgets.menubar.set_menu_model(Some(&menu));
        for command in seams::commands() {
            app.set_accels_for_action(&format!("app.{}", command.id), command.accels);
        }

        self.action(app, "save", |ctx| ctx.save_focused());
        self.action(app, "save_as", |ctx| ctx.save_as());
        self.action(app, "save_pdf", |ctx| ctx.save_pdf());
        self.action(app, "quick_note", |ctx| ctx.quick_note());
        self.action(app, "pin", |ctx| ctx.choose_pin());
        self.action(app, "pin_file", |ctx| {
            if let Some(path) = ctx.focused_path() {
                ctx.toggle_pin_file(&path);
            } else {
                ctx.set_status("Нет открытого файла");
            }
        });
        self.action(app, "close_file", |ctx| {
            if let Some(path) = ctx.focused_path() {
                ctx.close_file(&path);
            }
        });
        self.action(app, "preferences", |ctx| ctx.show_preferences());
        self.action(app, "quit", |ctx| ctx.widgets.window.close());
        self.action(app, "undo", |ctx| ctx.edit_undo());
        self.action(app, "redo", |ctx| ctx.edit_redo());
        self.action(app, "cut", |ctx| ctx.edit_clipboard(CellClip::Cut));
        self.action(app, "copy", |ctx| ctx.edit_clipboard(CellClip::Copy));
        self.action(app, "paste", |ctx| ctx.edit_clipboard(CellClip::Paste));
        self.action(app, "select_all", |ctx| ctx.edit_select_all());
        self.action(app, "table_add_column", |ctx| ctx.add_table_column());
        self.action(app, "back", |ctx| ctx.shift_history(true));
        self.action(app, "forward", |ctx| ctx.shift_history(false));
        self.action(app, "show_history", |ctx| ctx.show_panel("history"));
        self.action(app, "split", |ctx| ctx.toggle_split());
        self.action(app, "toggle_view", |ctx| ctx.toggle_view_mode());
        self.action(app, "show_open", |ctx| ctx.show_panel("open"));
        self.action(app, "next_open", |ctx| ctx.cycle_open(true));
        self.action(app, "prev_open", |ctx| ctx.cycle_open(false));
        let ctx = self.clone();
        let word_wrap = gio::SimpleAction::new_stateful(
            "word_wrap",
            None,
            &self.state.borrow().session.word_wrap.to_variant(),
        );
        word_wrap.connect_activate(move |action, _| {
            let current = action
                .state()
                .and_then(|state| state.get::<bool>())
                .unwrap_or(false);
            ctx.set_word_wrap(!current);
        });
        app.add_action(&word_wrap);
        self.action(app, "zoom_in", |ctx| ctx.bump_zoom(1));
        self.action(app, "zoom_out", |ctx| ctx.bump_zoom(-1));
        self.action(app, "text_zoom_in", |ctx| ctx.bump_text_zoom(1));
        self.action(app, "text_zoom_out", |ctx| ctx.bump_text_zoom(-1));
        self.action(app, "search", |ctx| ctx.show_panel("search"));
        self.action(app, "find", |ctx| ctx.show_find());
        self.action(app, "find_next", |ctx| ctx.find_again(true));
        self.action(app, "find_previous", |ctx| ctx.find_again(false));
        self.action(app, "quick_open", |ctx| ctx.quick_open());
        self.action(app, "reveal_disk", |ctx| {
            ctx.reveal_focused(TreePlace::Disk)
        });
        self.action(app, "reveal_workspace", |ctx| {
            ctx.reveal_focused(TreePlace::Workspace)
        });
        self.action(app, "browse_folder", |ctx| ctx.browse_focused());
        self.action(app, "browse_up", |ctx| {
            if ctx.state.borrow().browsing {
                ctx.folder_up();
            } else {
                ctx.browse_focused();
            }
        });
        app.set_accels_for_action("app.browse_up", &["<Alt>Up"]);
        self.action(app, "next_space", |ctx| ctx.cycle_space(true));
        self.action(app, "previous_space", |ctx| ctx.cycle_space(false));
        let ctx = self.clone();
        let space_index = gio::SimpleAction::new("space_index", Some(glib::VariantTy::INT32));
        space_index.connect_activate(move |_, param| {
            let Some(index) = param.and_then(|value| value.get::<i32>()) else {
                return;
            };
            if index < 0 {
                return;
            }
            ctx.activate_space_at(index as usize);
        });
        app.add_action(&space_index);
        for number in 1..=9 {
            app.set_accels_for_action(
                &format!("app.space_index({})", number - 1),
                &[
                    &format!("<Control>{number}"),
                    &format!("<Control>KP_{number}"),
                ],
            );
        }
    }

    fn install_external_drop(&self) {
        let target = gtk4::DropTarget::new(
            gtk4::gdk::FileList::static_type(),
            gtk4::gdk::DragAction::COPY,
        );
        target.set_types(&[gtk4::gdk::FileList::static_type(), gio::File::static_type()]);
        let ctx = self.clone();
        target.connect_drop(move |_, value, _, _| ctx.accept_dropped_files(value));
        self.widgets.window.add_controller(target);
    }

    fn accept_dropped_files(&self, value: &glib::Value) -> bool {
        let files = if let Ok(list) = value.get::<gtk4::gdk::FileList>() {
            list.files()
        } else if let Ok(file) = value.get::<gio::File>() {
            vec![file]
        } else {
            return false;
        };
        let mut opened = false;
        for file in files {
            let Some(path) = file.path() else {
                continue;
            };
            if path.is_file() {
                self.go(path, None);
                opened = true;
            }
        }
        if !opened {
            self.set_status("Не удалось открыть перетащенный файл");
        }
        opened
    }

    fn action(&self, app: &gtk4::Application, name: &str, run: impl Fn(Ctx) + 'static) {
        let ctx = self.clone();
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| run(ctx.clone()));
        app.add_action(&action);
    }

    fn bind(&self) {
        self.install_external_drop();
        self.install_render_clicks();
        let ctx = self.clone();
        self.widgets.nav_path.connect_activate(move |_| {
            ctx.submit_nav_path();
        });
        let escape = gtk4::EventControllerKey::new();
        let ctx = self.clone();
        escape.connect_key_pressed(move |_, key, _, _| {
            if key == gtk4::gdk::Key::Escape {
                ctx.fill_nav_path(true);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.widgets.nav_path.add_controller(escape);
        let ctx = self.clone();
        // Правки за последние AUTOSAVE_MS ещё не записаны. Если записать не
        // удалось, окно не закрывается; повторное закрытие — без сохранения.
        // Помним, о каких файлах уже предупредили: отказ, случившийся позже
        // с другим файлом, снова предупреждает.
        let warned = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
        self.widgets.window.connect_close_request(move |_| {
            let failed = ctx.write_all_dirty();
            ctx.save_session_now();
            let known = failed.iter().all(|path| warned.borrow().contains(path));
            if failed.is_empty() || known {
                return glib::Propagation::Proceed;
            }
            *warned.borrow_mut() = failed.clone();
            // Предупреждение действует недолго: закрытие через час — новое.
            let forget = warned.clone();
            glib::timeout_add_local_once(Duration::from_secs(60), move || {
                forget.borrow_mut().clear();
            });
            let names: Vec<String> = failed.iter().map(|p| p.display().to_string()).collect();
            ctx.set_status(&format!(
                "Не удалось записать: {}. Закройте окно ещё раз, чтобы выйти без сохранения.",
                names.join(", ")
            ));
            glib::Propagation::Stop
        });
        let ctx = self.clone();
        self.widgets
            .window
            .connect_notify_local(Some("focus-widget"), move |window, _| {
                let Some(focus) = gtk4::prelude::RootExt::focus(window) else {
                    return;
                };
                let menu = focus.is_ancestor(&ctx.widgets.menubar)
                    || focus.ancestor(gtk4::PopoverMenu::static_type()).is_some();
                if !menu {
                    ctx.state.borrow().last_focus.set(Some(&focus));
                }
            });
        let ctx = self.clone();
        self.widgets
            .window
            .connect_notify_local(Some("is-active"), move |window, _| {
                if !window.is_active() {
                    ctx.save_session_now();
                }
            });
        let ctx = self.clone();
        self.widgets
            .left_notebook
            .connect_switch_page(move |_, page, page_index| {
                let mut state = ctx.state.borrow_mut();
                let id = page.widget_name();
                if !id.is_empty() {
                    state.session.left_panel = id.to_string();
                }
                state.session.left_page = page_index;
                let notes = id == "notes";
                let workspace = id == "workspace";
                drop(state);
                ctx.state.borrow_mut().nav_dir = None;
                ctx.save_session();
                ctx.sync_activity();
                ctx.refresh_nav_path();
                if notes {
                    ctx.refresh_notes();
                }
                if workspace && !ctx.state.borrow().keep_space_tree {
                    ctx.show_space_list();
                }
            });
        let ctx = self.clone();
        self.widgets
            .right_notebook
            .connect_switch_page(move |_, page, page_index| {
                let mut state = ctx.state.borrow_mut();
                let id = page.widget_name();
                if !id.is_empty() {
                    state.session.right_panel = id.to_string();
                }
                state.session.right_page = page_index;
                drop(state);
                ctx.save_session();
            });
        let ctx = self.clone();
        self.widgets
            .left_notebook
            .connect_page_reordered(move |notebook, _, _| {
                if ctx.state.borrow().loading {
                    return;
                }
                let order = notebook_order(notebook);
                ctx.state.borrow_mut().session.left_order = order;
                ctx.save_session();
            });
        let ctx = self.clone();
        self.widgets
            .right_notebook
            .connect_page_reordered(move |notebook, _, _| {
                if ctx.state.borrow().loading {
                    return;
                }
                let order = notebook_order(notebook);
                ctx.state.borrow_mut().session.right_order = order;
                ctx.save_session();
            });

        let ctx = self.clone();
        self.widgets
            .notes_new
            .connect_clicked(move |_| ctx.quick_note());
        let ctx = self.clone();
        self.widgets
            .notes_group_flat
            .connect_clicked(move |_| ctx.set_note_group("flat"));
        let ctx = self.clone();
        self.widgets
            .notes_group_created
            .connect_clicked(move |_| ctx.set_note_group("created"));
        let ctx = self.clone();
        self.widgets
            .notes_group_modified
            .connect_clicked(move |_| ctx.set_note_group("modified"));
        let ctx = self.clone();
        self.widgets
            .notes_group_tags
            .connect_clicked(move |_| ctx.set_note_group("tags"));
        let ctx = self.clone();
        self.widgets
            .notes_tags_fold
            .connect_expanded_notify(move |fold| {
                if ctx.state.borrow().loading {
                    return;
                }
                ctx.state.borrow_mut().session.note_tags_open = fold.is_expanded();
                ctx.save_session();
            });
        // Состояние хранится в замыкании, а не угадывается по надписи кнопки.
        let ctx = self.clone();
        let expanded = Rc::new(Cell::new(false));
        self.widgets.notes_tags_all.connect_clicked(move |button| {
            let show_all = !expanded.get();
            expanded.set(show_all);
            let rows = if show_all { 5 } else { 3 };
            ctx.widgets
                .notes_tags_scroll
                .set_max_content_height(rows * 36);
            button.set_label(if show_all {
                "Три строки"
            } else {
                "Все теги"
            });
        });
        for button in self.widgets.activity_buttons.clone() {
            let ctx = self.clone();
            let id = button.widget_name().to_string();
            button.connect_clicked(move |button| {
                for other in &ctx.widgets.activity_buttons {
                    other.remove_css_class("activity-on");
                }
                button.add_css_class("activity-on");
                ctx.state.borrow_mut().session.left_panel = id.clone();
                ctx.show_panel(&id);
                if id == "workspace" {
                    ctx.show_space_list();
                }
                if !ctx.state.borrow().session.nav_open {
                    ctx.expand_nav();
                }
                ctx.sync_activity();
            });
        }
        let ctx = self.clone();
        self.widgets.nav_pin.connect_toggled(move |button| {
            ctx.set_nav_pinned(button.is_active());
        });
        let ctx = self.clone();
        self.widgets.nav_rail_pin.connect_toggled(move |button| {
            ctx.set_nav_pinned(button.is_active());
        });
        let ctx = self.clone();
        self.widgets.nav_fold.connect_clicked(move |_| {
            if ctx.state.borrow().session.nav_open {
                ctx.fold_nav();
            } else {
                ctx.expand_nav();
            }
        });
        let ctx = self.clone();
        self.widgets
            .nav_expand
            .connect_clicked(move |_| ctx.expand_nav());
        let ctx = self.clone();
        self.widgets.info_pin.connect_toggled(move |button| {
            ctx.set_info_pinned(button.is_active());
        });
        let ctx = self.clone();
        self.widgets
            .info_rail_pin
            .connect_toggled(move |button| ctx.set_info_pinned(button.is_active()));
        let ctx = self.clone();
        self.widgets
            .info_fold
            .connect_clicked(move |_| ctx.fold_info());
        let ctx = self.clone();
        self.widgets
            .info_expand
            .connect_clicked(move |_| ctx.expand_info());
        let ctx = self.clone();
        self.widgets
            .main_paned
            .connect_position_notify(move |paned| {
                if ctx.state.borrow().loading || ctx.state.borrow().dock_adjust {
                    return;
                }
                if !ctx.state.borrow().session.nav_open {
                    if paned.position() != session::ACTIVITY_WIDTH {
                        ctx.place_paned(paned, session::ACTIVITY_WIDTH);
                    }
                    return;
                }
                if ctx.window_moved_divider(paned, true) {
                    return;
                }
                let position = paned.position();
                let floor = ctx.nav_floor(paned);
                if position < floor {
                    ctx.place_paned(paned, floor);
                    return;
                }
                if !(session::NAV_MIN_WIDTH..=session::NAV_MAX_WIDTH).contains(&position) {
                    return;
                }
                ctx.state.borrow_mut().session.nav_width = position;
                ctx.save_session();
            });
        let ctx = self.clone();
        self.widgets
            .right_paned
            .connect_position_notify(move |paned| {
                if ctx.state.borrow().loading || ctx.state.borrow().dock_adjust {
                    return;
                }
                if !ctx.state.borrow().session.info_open {
                    let total = paned.width();
                    if total > 80 {
                        let target = total - session::DOCK_RAIL_WIDTH;
                        if (paned.position() - target).abs() > 6 {
                            ctx.place_paned(paned, target);
                        }
                    }
                    return;
                }
                if ctx.window_moved_divider(paned, false) {
                    return;
                }
                let total = paned.width();
                if total < 200 {
                    return;
                }
                let width = total - paned.position();
                let floor = ctx.info_floor(paned);
                if width < floor {
                    ctx.place_paned(paned, total - floor);
                    return;
                }
                if !(session::INFO_MIN_WIDTH..=session::INFO_MAX_WIDTH).contains(&width) {
                    return;
                }
                ctx.state.borrow_mut().session.info_width = width;
                ctx.save_session();
            });
        // Ширина окна изменилась: вернуть панели к сохранённой ширине,
        // насколько хватает места. max-position меняется вместе с шириной.
        for paned in [&self.widgets.main_paned, &self.widgets.right_paned] {
            let ctx = self.clone();
            paned.connect_notify_local(Some("max-position"), move |_, _| {
                ctx.schedule_dock_restore();
            });
        }
        let ctx = self.clone();
        // Панель заметок обновляется при показе, если заметки менялись, пока
        // она была скрыта (refresh_notes скрытую панель не перестраивает).
        let notes_ctx = self.clone();
        self.widgets.notes_host.connect_map(move |_| {
            if notes_ctx.state.borrow().notes_stale {
                let ctx = notes_ctx.clone();
                glib::idle_add_local_once(move || ctx.refresh_notes());
            }
        });
        self.widgets.right_paned.connect_map(move |_| {
            let ctx = ctx.clone();
            glib::idle_add_local_once(move || ctx.apply_info_dock());
        });

        for pane in 0..2 {
            let ctx = self.clone();
            let focus = gtk4::EventControllerFocus::new();
            focus.connect_enter(move |_| {
                ctx.state.borrow_mut().session.focused_pane = pane;
                ctx.follow_focus();
                ctx.autohide_docks();
                ctx.sync_ask_chip();
            });
            self.widgets.views[pane].add_controller(focus);
        }
        let ctx = self.clone();
        let click = gtk4::EventControllerLegacy::new();
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        click.connect_event(move |_, event| {
            if event.downcast_ref::<gtk4::gdk::ButtonEvent>().is_some() {
                ctx.autohide_docks();
            }
            glib::Propagation::Proceed
        });
        self.widgets.content_stack.add_controller(click);
        for view in &self.widgets.views {
            let ctx = self.clone();
            let keys = gtk4::EventControllerKey::new();
            keys.connect_key_pressed(move |_, key, _, modifier| {
                let typed = key.to_unicode().is_some_and(|c| !c.is_control())
                    && !modifier.intersects(
                        gtk4::gdk::ModifierType::CONTROL_MASK | gtk4::gdk::ModifierType::ALT_MASK,
                    );
                if typed && ctx.focused_path().is_none() {
                    ctx.set_status(
                        "Откройте файл или создайте заметку: без файла текст не сохранится",
                    );
                }
                glib::Propagation::Proceed
            });
            view.add_controller(keys);
        }

        let ctx = self.clone();
        self.widgets
            .history_list
            .connect_row_activated(move |_, row| {
                let index = row.index();
                if index < 0 {
                    return;
                }
                let path = ctx
                    .state
                    .borrow()
                    .session
                    .recent_files
                    .get(index as usize)
                    .cloned();
                if let Some(path) = path {
                    ctx.go(path, None);
                }
            });

        let ctx = self.clone();
        self.widgets
            .outline_list
            .connect_row_activated(move |_, row| ctx.jump_heading(row.index()));

        let ctx = self.clone();
        self.widgets
            .search_list
            .connect_row_activated(move |_, row| {
                let index = row.index();
                if index < 0 {
                    return;
                }
                let hit = ctx.state.borrow().search_hits.get(index as usize).cloned();
                if let Some(hit) = hit {
                    ctx.go(hit.path, Some(hit.line as u32));
                }
            });

        let ctx = self.clone();
        self.widgets
            .backlink_list
            .connect_row_activated(move |_, row| {
                let index = row.index();
                if index < 0 {
                    return;
                }
                let path = ctx.state.borrow().backlinks.get(index as usize).cloned();
                if let Some(path) = path {
                    ctx.go(path, None);
                }
            });

        let ctx = self.clone();
        self.widgets.link_clear.connect_clicked(move |_| {
            ctx.state.borrow_mut().tag_query = None;
            ctx.refresh_backlinks();
            ctx.refresh_tag_chips();
        });

        let ctx = self.clone();
        self.widgets
            .search_entry
            .connect_search_changed(move |_| ctx.schedule_search());
        let ctx = self.clone();
        self.widgets
            .search_entry
            .connect_activate(move |_| ctx.run_search());

        self.watch_table_widths();
        let ctx = self.clone();
        self.widgets
            .bar_zoom_spin
            .connect_value_changed(move |spin| {
                ctx.set_zoom_pt(spin.value() as i32);
            });
        let ctx = self.clone();
        self.widgets
            .bar_text_spin
            .connect_value_changed(move |spin| {
                ctx.set_text_pt(spin.value() as i32);
            });
        let ctx = self.clone();
        self.widgets
            .open_mode_dropdown
            .connect_selected_notify(move |dropdown| {
                if ctx.state.borrow().loading {
                    return;
                }
                let mode = mode_from_dropdown(dropdown.selected());
                ctx.change_view_mode(mode);
            });
        let ctx = self.clone();
        self.widgets.mode_button.connect_clicked(move |_| {
            if ctx.state.borrow().browsing {
                ctx.toggle_view_mode();
            }
        });
        let ctx = self.clone();
        self.widgets
            .view_toggle
            .connect_clicked(move |_| ctx.toggle_view_mode());
        let ctx = self.clone();
        self.widgets
            .open_list
            .connect_row_activated(move |_, row| ctx.activate_open_row(row));
        let ctx = self.clone();
        self.widgets.catalog_button.connect_clicked(move |button| {
            ctx.show_catalog_menu(button);
        });
        let ctx = self.clone();
        self.widgets
            .folder_up
            .connect_clicked(move |_| ctx.folder_up());
        let ctx = self.clone();
        self.widgets
            .folder_view
            .connect_activate(move |_, position| ctx.open_folder_item(position));
        let ctx = self.clone();
        let folder_keys = gtk4::EventControllerKey::new();
        folder_keys.connect_key_pressed(move |_, key, _, _| {
            if key == gtk4::gdk::Key::BackSpace && ctx.state.borrow().browsing {
                ctx.folder_up();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.widgets.folder_view.add_controller(folder_keys);
        let ctx = self.clone();
        self.widgets
            .back_button
            .connect_clicked(move |_| ctx.shift_history(true));
        let ctx = self.clone();
        self.widgets
            .forward_button
            .connect_clicked(move |_| ctx.shift_history(false));
        let ctx = self.clone();
        let nav_keys = gtk4::EventControllerKey::new();
        nav_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        nav_keys.connect_key_pressed(move |_, key, _, modifier| {
            let alt = modifier.contains(gtk4::gdk::ModifierType::ALT_MASK);
            if !alt || !ctx.preview_focused() {
                return glib::Propagation::Proceed;
            }
            if key == gtk4::gdk::Key::Left {
                ctx.shift_history(true);
                return glib::Propagation::Stop;
            }
            if key == gtk4::gdk::Key::Right {
                ctx.shift_history(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.widgets.window.add_controller(nav_keys);
        let ctx = self.clone();
        let nav_click = gtk4::GestureClick::new();
        nav_click.set_button(0);
        nav_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        nav_click.connect_pressed(move |gesture, _, _, _| match gesture.current_button() {
            8 => {
                ctx.shift_history(true);
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            }
            9 => {
                ctx.shift_history(false);
                gesture.set_state(gtk4::EventSequenceState::Claimed);
            }
            _ => {}
        });
        self.widgets.window.add_controller(nav_click);
        let ctx = self.clone();
        self.widgets.pin_file_button.connect_clicked(move |_| {
            if let Some(path) = ctx.focused_path() {
                ctx.toggle_pin_file(&path);
            }
        });
        let ctx = self.clone();
        self.widgets
            .find_entry
            .connect_activate(move |_| ctx.find_move(true));
        let ctx = self.clone();
        let find_keys = gtk4::EventControllerKey::new();
        // Раньше самого поля: оно забирало Shift+Enter и искало вперёд.
        find_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        find_keys.connect_key_pressed(move |_, key, _, modifier| {
            if key == gtk4::gdk::Key::Escape {
                ctx.hide_find();
                return glib::Propagation::Stop;
            }
            if matches!(key, gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter)
                && modifier.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
            {
                ctx.find_move(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.widgets.find_entry.add_controller(find_keys);

        let ctx = self.clone();
        self.widgets.preview.connect_load_changed(move |_, event| {
            // Committed — прежняя страница уже сменилась новой. Finished ждать
            // нельзя: он приходит после всех картинок. Размеры картинок
            // указаны в странице, поэтому она больше не сдвинется.
            if event != webkit6::LoadEvent::Committed {
                return;
            }
            let jump = {
                let mut state = ctx.state.borrow_mut();
                state.preview_loading = false;
                state.preview_jump.take()
            };
            if let Some(line) = jump {
                ctx.scroll_preview_to_line(line, 0);
            }
        });
        let ctx = self.clone();
        let crashed = Cell::new(None::<std::time::Instant>);
        self.widgets
            .preview
            .connect_web_process_terminated(move |_, _| {
                {
                    let mut state = ctx.state.borrow_mut();
                    state.preview_page = None;
                    state.preview_loading = false;
                }
                // Страница осталась пустой: показать заново. Если она роняет
                // процесс раз за разом, остановиться.
                let recent = crashed.replace(Some(std::time::Instant::now()));
                if recent.is_some_and(|at| at.elapsed() < Duration::from_secs(20)) {
                    ctx.set_status("Предпросмотр этого файла не открывается");
                    return;
                }
                let ctx = ctx.clone();
                glib::idle_add_local_once(move || ctx.refresh_preview_now());
            });
        // «Обновить», «Назад» и «Вперёд» самого WebKit уводили со страницы
        // заметки, и приложение об этом не знало.
        self.widgets.preview.connect_context_menu(|_, menu, _| {
            use webkit6::ContextMenuAction as Item;
            for item in menu.items() {
                if matches!(
                    item.stock_action(),
                    Item::GoBack
                        | Item::GoForward
                        | Item::Stop
                        | Item::Reload
                        | Item::OpenLink
                        | Item::OpenLinkInNewWindow
                        | Item::DownloadLinkToDisk
                        | Item::OpenImageInNewWindow
                        | Item::DownloadImageToDisk
                        | Item::OpenFrameInNewWindow
                ) {
                    menu.remove(&item);
                }
            }
            menu.n_items() == 0
        });
        let ctx = self.clone();
        self.widgets
            .preview
            .connect_decide_policy(move |_, decision, kind| {
                if kind != webkit6::PolicyDecisionType::NavigationAction {
                    return false;
                }
                let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
                    return false;
                };
                let Some(mut action) = nav.navigation_action() else {
                    return false;
                };
                let Some(request) = action.request() else {
                    return false;
                };
                let Some(uri) = request.uri() else {
                    return false;
                };
                // Переходы по ссылкам — только по клику пользователя. Без клика
                // разрешена лишь страница, которую загрузило само приложение:
                // иначе <meta refresh> или <iframe> в чужой заметке открывали
                // произвольный файл (twopen:) или показывали file: вне её.
                // JavaScript в предпросмотре выключен (кроме встроенного
                // просмотрщика PDF), поэтому LinkClicked бывает только от
                // настоящего клика.
                let clicked = action.navigation_type() == webkit6::NavigationType::LinkClicked;
                let allowed = clicked || ctx.preview_expects(&uri);
                crate::ui::prof::note_nav(&uri, clicked, allowed);
                if !allowed {
                    decision.ignore();
                    return true;
                }
                if !clicked {
                    return false;
                }
                ctx.handle_uri(&uri, decision)
            });

        let state = self.state.clone();
        self.widgets.graph.set_draw_func(move |area, cr, _, _| {
            // Без копии всего графа на каждый кадр отрисовки.
            let state = state.borrow();
            paint_graph(area, cr, &state.graph);
        });
        let ctx = self.clone();
        self.widgets
            .graph
            .connect_resize(move |_, _, _| ctx.relayout_graph());
        let ctx = self.clone();
        self.widgets.graph.connect_map(move |_| {
            let ctx = ctx.clone();
            glib::idle_add_local_once(move || ctx.relayout_graph());
        });
        let ctx = self.clone();
        let click = gtk4::GestureClick::new();
        click.connect_released(move |_, _, x, y| {
            let path = ctx
                .state
                .borrow()
                .graph
                .hit(x, y)
                .map(|node| node.path.clone());
            if let Some(path) = path {
                ctx.go(path, None);
            }
        });
        self.widgets.graph.add_controller(click);
    }

    fn mount_disk(&self) {
        let (scroll, list) = file_tree(Path::new("/"), self.tree_actions(), false);
        self.watch_tree_directory(&list);
        *self.widgets.disk_list.borrow_mut() = Some(list);
        let index = notebook_index_of(&self.widgets.left_notebook, "disk").unwrap_or(0);
        replace_notebook_page(&self.widgets.left_notebook, index, &scroll);
    }

    fn mount_workspace(&self) {
        self.show_space_list();
    }

    fn show_space_list(&self) {
        clear_box(&self.widgets.workspace_slot);
        self.widgets.workspace_folds.borrow_mut().clear();
        self.widgets.workspace_lists.borrow_mut().clear();
        *self.widgets.workspace_list.borrow_mut() = None;
        let pins = self.state.borrow().session.pins.clone();
        let active = self.state.borrow().session.active_pin;
        if pins.is_empty() {
            self.refresh_nav_path();
            let label = gtk4::Label::new(Some(
                "Запините каталог из меню файла или правой кнопкой в дереве",
            ));
            label.set_margin_top(12);
            label.set_wrap(true);
            label.set_margin_start(8);
            label.set_margin_end(8);
            self.widgets.workspace_slot.append(&label);
            return;
        }
        let list = gtk4::ListBox::new();
        list.add_css_class("navigation-sidebar");
        list.add_css_class("file-list");
        list.set_vexpand(true);
        let skip_activate = std::rc::Rc::new(std::cell::Cell::new(false));
        for (index, pin) in pins.iter().enumerate() {
            let name = pin
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("каталог");
            let title = gtk4::Label::new(Some(name));
            title.set_halign(gtk4::Align::Start);
            title.set_hexpand(true);
            title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            if Some(index) == active {
                title.add_css_class("heading");
            }
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            row.add_css_class("file-row");
            row.set_can_target(false);
            row.set_tooltip_text(Some(&pin.display().to_string()));
            let icon = gtk4::Image::from_icon_name("folder-symbolic");
            icon.set_pixel_size(16);
            icon.set_can_target(false);
            title.set_can_target(false);
            let close = gtk4::Button::from_icon_name("window-close-symbolic");
            close.add_css_class("flat");
            close.add_css_class("row-action");
            close.set_tooltip_text(Some("Убрать пространство"));
            let ctx = self.clone();
            let skip = skip_activate.clone();
            close.connect_clicked(move |_| {
                skip.set(true);
                ctx.remove_pin(index);
            });
            row.append(&icon);
            row.append(&title);
            row.append(&close);
            list.append(&row);
        }
        let ctx = self.clone();
        list.connect_row_activated(move |_, row| {
            if skip_activate.replace(false) {
                return;
            }
            let index = row.index();
            if index >= 0 {
                ctx.activate_pin(index as usize);
            }
        });
        self.widgets.workspace_slot.append(&scrolled(&list));
        self.refresh_nav_path();
    }

    fn show_space_tree(&self) {
        clear_box(&self.widgets.workspace_slot);
        self.widgets.workspace_folds.borrow_mut().clear();
        self.widgets.workspace_lists.borrow_mut().clear();
        let Some(pin) = self.pin_path() else {
            self.show_space_list();
            return;
        };
        let back = gtk4::Button::with_label("Все пространства");
        back.add_css_class("flat");
        back.set_halign(gtk4::Align::Start);
        back.set_margin_start(6);
        back.set_margin_top(4);
        back.set_margin_bottom(4);
        let ctx = self.clone();
        back.connect_clicked(move |_| ctx.show_space_list());
        let (scroll, list) = file_tree(&pin, self.workspace_actions(&pin), true);
        self.watch_tree_directory(&list);
        scroll.set_vexpand(true);
        *self.widgets.workspace_list.borrow_mut() = Some(list);
        self.widgets.workspace_slot.append(&back);
        self.widgets.workspace_slot.append(&scroll);
        self.refresh_nav_path();
    }

    fn workspace_actions(&self, pin: &Path) -> TreeActions {
        let mut actions = self.tree_actions();
        let ctx = self.clone();
        let pin = pin.to_path_buf();
        let open = actions.open.clone();
        actions.open = Rc::new(move |path| {
            ctx.use_space(&pin);
            open(path);
        });
        actions
    }

    fn use_space(&self, pin: &Path) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let Some(index) = state.session.pins.iter().position(|item| item == pin) else {
                return;
            };
            if state.session.active_pin == Some(index) {
                false
            } else {
                state.session.active_pin = Some(index);
                true
            }
        };
        if changed {
            if let Some(index) = self.state.borrow().session.active_pin {
                if let Some(list) = self.widgets.workspace_lists.borrow().get(index).cloned() {
                    *self.widgets.workspace_list.borrow_mut() = Some(list);
                }
            }
            self.rebuild_pins();
            self.reindex();
            self.save_session();
        }
    }

    fn open_space_tree(&self) {
        self.state.borrow_mut().keep_space_tree = true;
        self.show_space_tree();
        self.show_panel("workspace");
        self.state.borrow_mut().keep_space_tree = false;
    }

    fn reveal_focused(&self, place: TreePlace) {
        let Some(path) = self.focused_path() else {
            self.set_status("Нет открытого файла");
            return;
        };
        self.reveal_path(path, place);
    }

    fn reveal_path(&self, path: PathBuf, place: TreePlace) {
        match place {
            TreePlace::Disk => {
                self.show_panel("disk");
                let Some(list) = self.widgets.disk_list.borrow().clone() else {
                    return;
                };
                reveal_in_tree(list, PathBuf::from("/"), path, self.tree_notice());
            }
            TreePlace::Workspace => {
                self.open_space_tree();
                let Some(pin) = self.pin_path() else {
                    self.set_status("Сначала запините пространство");
                    return;
                };
                if !path.starts_with(&pin) {
                    self.set_status("Файл лежит вне запиненного пространства");
                    return;
                }
                self.show_panel("workspace");
                let Some(list) = self.widgets.workspace_list.borrow().clone() else {
                    self.set_status("Дерево пространства ещё не построено");
                    return;
                };
                reveal_in_tree(list, pin, path, self.tree_notice());
            }
        }
    }

    fn tree_actions(&self) -> TreeActions {
        let ctx = self.clone();
        let open = Rc::new(move |path: PathBuf| ctx.go(path, None));
        let ctx = self.clone();
        let pin = Rc::new(move |path: PathBuf| ctx.add_pin(path));
        let ctx = self.clone();
        let notice = Rc::new(move |text: String| ctx.set_status(&text));
        let ctx = self.clone();
        let reveal_disk = Rc::new(move |path: PathBuf| ctx.reveal_path(path, TreePlace::Disk));
        let ctx = self.clone();
        let reveal_workspace =
            Rc::new(move |path: PathBuf| ctx.reveal_path(path, TreePlace::Workspace));
        let ctx = self.clone();
        let pin_file = Rc::new(move |path: PathBuf| ctx.toggle_pin_file(&path));
        let ctx = self.clone();
        let browse = Rc::new(move |path: PathBuf| ctx.show_folder(path));
        let ctx = self.clone();
        let mkdir = Rc::new(move |path: PathBuf| ctx.prompt_directory(path));
        let ctx = self.clone();
        let mkfile = Rc::new(move |path: PathBuf| ctx.prompt_file(path));
        let ctx = self.clone();
        let is_pinned = Rc::new(move |path: &Path| {
            ctx.state
                .borrow()
                .session
                .pinned_files
                .iter()
                .any(|item| item == path)
        });
        TreeActions {
            open,
            pin,
            pin_file,
            is_pinned,
            notice,
            reveal_disk,
            reveal_workspace,
            browse,
            mkdir,
            mkfile,
        }
    }

    fn prompt_directory(&self, parent: PathBuf) {
        let ctx = self.clone();
        self.prompt_entry(
            "Новый каталог",
            "Имя каталога",
            parent,
            move |folder, raw| ctx.make_directory(folder, raw),
        );
    }

    fn prompt_file(&self, parent: PathBuf) {
        let ctx = self.clone();
        self.prompt_entry(
            "Новый файл",
            "Имя файла",
            parent,
            move |folder, raw| ctx.make_file(folder, raw),
        );
    }

    fn prompt_entry(
        &self,
        title: &str,
        placeholder: &str,
        parent: PathBuf,
        on_submit: impl Fn(&Path, &str) -> bool + 'static,
    ) {
        let window = gtk4::Window::builder()
            .transient_for(&self.widgets.window)
            .modal(true)
            .title(title)
            .default_width(420)
            .build();
        window.add_css_class("prompt-dialog");
        let box_ = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        box_.set_margin_top(12);
        box_.set_margin_bottom(12);
        box_.set_margin_start(12);
        box_.set_margin_end(12);
        let hint = gtk4::Label::new(Some(&parent.display().to_string()));
        hint.add_css_class("dim-label");
        hint.set_halign(gtk4::Align::Start);
        hint.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        hint.set_tooltip_text(Some(&parent.display().to_string()));
        let entry = gtk4::Entry::new();
        entry.set_placeholder_text(Some(placeholder));
        entry.set_activates_default(true);
        let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        buttons.set_halign(gtk4::Align::End);
        let cancel = gtk4::Button::with_label("Отмена");
        let create = gtk4::Button::with_label("Создать");
        create.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&create);
        box_.append(&hint);
        box_.append(&entry);
        box_.append(&buttons);
        window.set_child(Some(&box_));
        window.set_default_widget(Some(&create));
        let close = window.clone();
        cancel.connect_clicked(move |_| close.close());
        let submit = window.clone();
        let folder = parent.clone();
        let focused = entry.clone();
        create.connect_clicked(move |_| {
            if on_submit(&folder, &entry.text()) {
                submit.close();
            }
        });
        window.present();
        focused.grab_focus();
    }

    fn make_directory(&self, parent: &Path, raw: &str) -> bool {
        let name = match directory_name(raw) {
            Ok(name) => name,
            Err(message) => {
                self.set_status(message);
                return false;
            }
        };
        let target = parent.join(name);
        if target.exists() {
            self.set_status("Такое имя уже есть");
            return false;
        }
        match std::fs::create_dir(&target) {
            Ok(()) => {
                self.set_status("Каталог создан");
                true
            }
            Err(error) => {
                self.set_status(&format!("Не удалось создать каталог: {error}"));
                false
            }
        }
    }

    fn make_file(&self, parent: &Path, raw: &str) -> bool {
        let name = match file_name(raw) {
            Ok(name) => name,
            Err(message) => {
                self.set_status(message);
                return false;
            }
        };
        let target = parent.join(name);
        if target.exists() {
            self.set_status("Такое имя уже есть");
            return false;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(_) => {
                self.set_status("Файл создан");
                self.go(target, None);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.set_status("Такое имя уже есть");
                false
            }
            Err(error) => {
                self.set_status(&format!("Не удалось создать файл: {error}"));
                false
            }
        }
    }

    fn tree_notice(&self) -> Rc<dyn Fn(String)> {
        let ctx = self.clone();
        Rc::new(move |text| ctx.set_status(&text))
    }

    fn restore(&self) {
        let _prof = crate::ui::prof::span("restore");
        self.state.borrow_mut().loading = true;
        let session = self.state.borrow().session.clone();
        self.apply_ui_zoom();
        self.apply_text_zoom();
        self.widgets.second_scroll.set_visible(session.split);
        if let Some(parent) = self.widgets.second_scroll.parent() {
            parent.set_visible(session.split);
        }
        self.rebuild_pins();
        self.mount_workspace();
        apply_notebook_order(&self.widgets.left_notebook, &session.left_order);
        apply_notebook_order(&self.widgets.right_notebook, &session.right_order);
        self.widgets.left_notebook.set_current_page(Some(
            notebook_index_of(&self.widgets.left_notebook, &session.left_panel).unwrap_or(0),
        ));
        self.widgets.right_notebook.set_current_page(Some(
            notebook_index_of(&self.widgets.right_notebook, &session.right_panel).unwrap_or(0),
        ));
        self.apply_nav_dock();
        self.apply_info_dock();
        self.apply_wrap();
        if let Some(path) = session.pane_paths.first().cloned().flatten() {
            self.state.borrow_mut().session.focused_pane = 0;
            self.open_path(path);
        }
        if session.split {
            if let Some(path) = session.pane_paths.get(1).cloned().flatten() {
                self.state.borrow_mut().session.focused_pane = 1;
                self.open_path(path);
            }
        }
        self.state.borrow_mut().session.focused_pane = session.focused_pane.min(1);
        let focused = self.focused_path();
        let mode = if focused
            .as_deref()
            .is_some_and(text_workspace::notes::is_inbox)
        {
            ViewMode::Edit
        } else {
            focused
                .as_deref()
                .and_then(|path| session.mode_of(path))
                .unwrap_or(session.view_mode)
        };
        self.state.borrow_mut().view_mode = mode;
        self.state.borrow_mut().session.view_mode = mode;
        if let Some(path) = focused {
            if text_workspace::notes::is_inbox(&path) {
                self.state
                    .borrow_mut()
                    .session
                    .remember_mode(path, ViewMode::Edit);
            }
        }
        self.follow_focus();
        self.refresh_open_list();
        self.apply_view_mode();
        self.apply_wrap();
        self.restore_carets(&session);
        self.state.borrow_mut().loading = false;
        // Пока восстанавливалась сессия, страница не строилась: PDF или видео
        // из прошлого запуска ждали конца индексации.
        if self
            .focused_path()
            .is_some_and(|path| kind::is_view_only(&path))
        {
            self.refresh_preview_now();
        }
        self.save_session();
        // Индекс, заметки и проверка всех путей — после показа окна.
        let ctx = self.clone();
        glib::idle_add_local_once(move || {
            ctx.reindex();
            ctx.refresh_notes();
            ctx.prune_missing_paths();
        });
    }

    fn prune_missing_paths(&self) {
        let session = self.state.borrow().session.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(session.sweep_missing());
        });
        let ctx = self.clone();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            match receiver.try_recv() {
                Ok(gone) => {
                    ctx.drop_missing_paths(gone);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            }
        });
    }

    fn drop_missing_paths(&self, gone: session::SessionSweep) {
        if gone.pins.is_empty() && gone.files.is_empty() {
            return;
        }
        let focused = self.focused_path();
        {
            let mut state = self.state.borrow_mut();
            let open = state.buffers.keys().cloned().collect::<Vec<_>>();
            let drop_file = |path: &Path| {
                gone.files.iter().any(|item| item == path) && !open.iter().any(|item| item == path)
            };
            for pin in &gone.pins {
                state.session.remove_pin(pin);
            }
            state.session.open_files.retain(|path| !drop_file(path));
            state.session.recent_files.retain(|path| !drop_file(path));
            state.session.carets.retain(|place| !drop_file(&place.path));
            state
                .session
                .file_modes
                .retain(|item| !drop_file(&item.path));
            for pane in &mut state.session.pane_paths {
                if pane.as_ref().is_some_and(|path| drop_file(path)) {
                    *pane = None;
                }
            }
        }
        if !gone.pins.is_empty() {
            self.mount_workspace();
            self.reindex();
        }
        self.refresh_open_list();
        if focused.is_some_and(|path| gone.files.iter().any(|item| item == &path))
            && self.focused_path().is_none()
        {
            self.follow_focus();
        }
        self.save_session();
    }

    fn choose_pin(&self) {
        let dialog = gtk4::FileDialog::builder()
            .title("Запинить каталог")
            .modal(true)
            .build();
        let ctx = self.clone();
        let window = self.widgets.window.clone();
        dialog.select_folder(Some(&window), None::<&gio::Cancellable>, move |result| {
            if let Ok(file) = result {
                if let Some(path) = file.path() {
                    ctx.add_pin(path);
                }
            }
        });
    }

    fn add_pin(&self, path: PathBuf) {
        if !path.is_dir() {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            if let Some(index) = state.session.pins.iter().position(|pin| pin == &path) {
                state.session.active_pin = Some(index);
            } else {
                state.session.pins.push(path);
                state.session.active_pin = Some(state.session.pins.len() - 1);
            }
        }
        self.rebuild_pins();
        self.reindex();
        self.open_space_tree();
        self.save_session();
    }

    fn activate_pin(&self, index: usize) {
        if self.state.borrow().session.pins.get(index).is_none() {
            return;
        }
        // То же пространство: перечитывать его целиком незачем.
        let known = {
            let state = self.state.borrow();
            state.session.active_pin == Some(index) && !state.index.files.is_empty()
        };
        self.state.borrow_mut().session.active_pin = Some(index);
        let name = self
            .state
            .borrow()
            .session
            .pins
            .get(index)
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "каталог".to_string());
        self.rebuild_pins();
        if !known {
            self.reindex();
            self.restart_search();
        }
        self.open_space_tree();
        self.save_session();
        self.set_status(&format!(
            "Пространство «{name}»: дерево, поиск, входящие и граф"
        ));
    }

    fn activate_space_at(&self, index: usize) {
        let len = self.state.borrow().session.pins.len();
        if len == 0 {
            self.set_status("Нет запиненного пространства");
            return;
        }
        if index >= len {
            self.set_status("Нет пространства с таким номером");
            return;
        }
        self.activate_pin(index);
    }

    fn cycle_space(&self, forward: bool) {
        let (len, active) = {
            let session = &self.state.borrow().session;
            (session.pins.len(), session.active_pin)
        };
        let Some(index) = cycle_index(len, active, forward) else {
            self.set_status("Нет запиненного пространства");
            return;
        };
        self.activate_pin(index);
    }

    fn focused_tree(&self) -> Option<gtk4::ListView> {
        let disk = self.widgets.disk_list.borrow().clone();
        let workspace = self.widgets.workspace_list.borrow().clone();
        let mut widget = gtk4::prelude::GtkWindowExt::focus(&self.widgets.window)?;
        loop {
            if let Ok(list) = widget.clone().downcast::<gtk4::ListView>() {
                if disk.as_ref().is_some_and(|item| item == &list)
                    || workspace.as_ref().is_some_and(|item| item == &list)
                {
                    return Some(list);
                }
            }
            widget = widget.parent()?;
        }
    }

    fn copy_focused_tree_path(&self) -> bool {
        let Some(list) = self.focused_tree() else {
            return false;
        };
        let Some(path) = selected_tree_row(&list).as_ref().and_then(row_path) else {
            return false;
        };
        let Some(display) = gtk4::gdk::Display::default() else {
            return false;
        };
        display.clipboard().set_text(&path.display().to_string());
        self.set_status("Путь скопирован");
        true
    }

    fn remove_pin(&self, index: usize) {
        {
            let mut state = self.state.borrow_mut();
            if index >= state.session.pins.len() {
                return;
            }
            let path = state.session.pins[index].clone();
            state.session.remove_pin(&path);
        }
        self.rebuild_pins();
        self.show_space_list();
        self.reindex();
        self.save_session();
    }

    fn toggle_split(&self) {
        // Таблицы сейчас пересоберутся: набранное в ячейке — в текст.
        if self.any_table_cell_focused() {
            self.deactivate_table_cells();
        }
        let split = !self.state.borrow().session.split;
        self.state.borrow_mut().session.split = split;
        self.widgets.second_scroll.set_visible(split);
        if let Some(parent) = self.widgets.second_scroll.parent() {
            parent.set_visible(split);
        }
        if split {
            let height = self.widgets.editor_paned.height();
            if height > 80 {
                self.widgets.editor_paned.set_position(height / 2);
            }
        } else {
            self.widgets.editor_paned.set_position(10_000);
            self.state.borrow_mut().session.focused_pane = 0;
        }
        // Сетки таблиц второй панели строятся только при разделённом окне.
        self.rebuild_render();
        // Заголовок, оглавление и ссылки могли остаться от второй панели.
        self.follow_focus();
        self.save_session();
        self.set_status(if split {
            "Вторая панель открыта"
        } else {
            "Вторая панель скрыта"
        });
    }

    fn bump_zoom(&self, delta: i32) {
        let next = zoom::step(self.state.borrow().session.zoom_pt, delta);
        self.state.borrow_mut().session.zoom_pt = next;
        self.apply_ui_zoom();
        self.save_session();
    }

    fn bump_text_zoom(&self, delta: i32) {
        let next = zoom::step(self.state.borrow().session.text_pt, delta);
        self.state.borrow_mut().session.text_pt = next;
        self.apply_text_zoom();
        self.save_session();
    }

    fn apply_ui_zoom(&self) {
        let pt = self.state.borrow().session.zoom_pt;
        self.widgets.css.load_from_string(&zoom::ui_css(pt));
        assign_spin(&self.widgets.bar_zoom_spin, pt);
        if let Some(spin) = self.widgets.zoom_spin.borrow().clone() {
            assign_spin(&spin, pt);
        }
        self.set_status("Масштаб окна");
    }

    fn apply_text_zoom(&self) {
        let pt = self.state.borrow().session.text_pt;
        self.widgets.text_css.load_from_string(&zoom::text_css(pt));
        self.widgets.preview.set_zoom_level(zoom::webkit_factor(pt));
        self.apply_text_zoom_tags();
        self.sync_table_grid_widths();
        // Высота курсора в ячейках привязана к размеру текста.
        self.resize_cell_carets();
        assign_spin(&self.widgets.bar_text_spin, pt);
        if let Some(spin) = self.widgets.text_spin.borrow().clone() {
            assign_spin(&spin, pt);
        }
        self.set_status("Масштаб текста");
    }

    fn follow_focus(&self) {
        let _prof = crate::ui::prof::span("follow_focus");
        self.state.borrow_mut().nav_dir = None;
        self.apply_saved_mode();
        let path = self.focused_path();
        match &path {
            Some(path) => {
                let shown = path.display().to_string();
                self.widgets.title_name.set_text(&file_label(path));
                self.widgets.title_name.set_tooltip_text(Some(&shown));
                self.widgets
                    .path_label
                    .set_text(&short_dir(path.parent().unwrap_or(path)));
                self.widgets.path_label.set_tooltip_text(Some(&shown));
                self.widgets
                    .window
                    .set_title(Some(&format!("{} — {APP_TITLE}", file_label(path))));
                self.widgets.doc_label.set_text(&file_label(path));
                self.widgets
                    .doc_label
                    .set_tooltip_text(Some(&path.display().to_string()));
            }
            None => {
                self.widgets.title_name.set_text(APP_TITLE);
                self.widgets.title_name.set_tooltip_text(None);
                self.widgets.path_label.set_text("");
                self.widgets.path_label.set_tooltip_text(None);
                self.widgets.window.set_title(Some(APP_TITLE));
                self.widgets.doc_label.set_text("Файл не открыт");
                self.widgets.doc_label.set_tooltip_text(None);
            }
        }
        self.refresh_outline();
        self.refresh_file_facts();
        if !self.state.borrow().loading {
            // В режиме «Просмотр» страницу строит apply_view_mode ниже;
            // раньше Markdown разбирался и грузился в WebKit дважды.
            if !self.preview_page_shown() {
                self.refresh_preview_now();
            }
            self.refresh_side_panels();
        }
        if let Some(path) = &path {
            self.index_file_seen(path);
        }
        self.refresh_open_list();
        self.apply_view_mode();
        self.update_pin_button();
    }

    /// Открыт файл, которого индекс ещё не знает: создан здесь или другой
    /// программой после обхода. Раньше ссылки на него не работали до
    /// перезапуска.
    fn index_file_seen(&self, path: &Path) {
        let fresh = {
            let state = self.state.borrow();
            !state.loading
                && is_markdown(path)
                && !state.index.truncated
                && !state.index.files.is_empty()
                && state
                    .session
                    .active_pin_path()
                    .is_some_and(|pin| index::is_within(pin, path))
                && state
                    .index
                    .files
                    .binary_search(&path.to_path_buf())
                    .is_err()
        };
        if !fresh || !path.is_file() {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.index.add_file(path.to_path_buf());
            state.links_gen += 1;
        }
        self.refresh_side_panels();
    }

    pub(super) fn index_file_gone(&self, path: &Path) {
        let known = {
            let state = self.state.borrow();
            state.index.files.binary_search(&path.to_path_buf()).is_ok()
        };
        if !known {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.index.remove_file(path);
            state.links_gen += 1;
        }
        self.refresh_side_panels();
    }

    /// Сменилось пространство: прежние находки относятся к другому каталогу.
    fn restart_search(&self) {
        clear_list(&self.widgets.search_list);
        self.state.borrow_mut().search_hits.clear();
        if !self.widgets.search_entry.text().is_empty() {
            self.schedule_search();
        }
    }

    fn toggle_view_mode(&self) {
        if self.state.borrow().browsing {
            self.state.borrow_mut().browsing = false;
            self.apply_view_mode();
            return;
        }
        if self
            .focused_path()
            .is_some_and(|path| kind::is_view_only(&path))
        {
            self.set_status("Этот файл только для просмотра");
            return;
        }
        let next = match self.state.borrow().view_mode {
            ViewMode::Edit => ViewMode::Preview,
            ViewMode::Preview => ViewMode::Edit,
        };
        self.change_view_mode(next);
    }

    fn change_view_mode(&self, next: ViewMode) {
        let browsing = self.state.borrow().browsing;
        if browsing {
            self.state.borrow_mut().browsing = false;
        }
        if self.state.borrow().view_mode == next {
            if browsing {
                self.apply_view_mode();
            }
            return;
        }
        let tick = {
            let mut state = self.state.borrow_mut();
            state.mode_tick += 1;
            state.mode_tick
        };
        let from_preview = self.state.borrow().view_mode == ViewMode::Preview
            && self.focused_path().is_some_and(|path| is_markdown(&path));
        if from_preview {
            let ctx = self.clone();
            self.read_preview_anchor(move |line| {
                if ctx.state.borrow().mode_tick != tick {
                    return;
                }
                ctx.finish_view_mode(next, line);
            });
            return;
        }
        let line = if self.focused_path().is_some_and(|path| is_markdown(&path)) {
            self.editor_anchor_line()
        } else {
            None
        };
        self.finish_view_mode(next, line);
    }

    fn finish_view_mode(&self, next: ViewMode, anchor: Option<u32>) {
        // Страница называет строку начала абзаца или блока кода, а не ту, что
        // была в редакторе. Сравнивать их нельзя: курсор сдвигался и без
        // прокрутки. Поэтому страница сравнивается сама с собой.
        let path = self.focused_path();
        let from = self.state.borrow_mut().mode_from.take();
        let still = from
            .filter(|from| next == ViewMode::Edit && Some(&from.path) == path.as_ref())
            .filter(|from| from.page.is_none() || from.page == anchor)
            .map(|from| from.line);
        self.state.borrow_mut().view_mode = next;
        self.state.borrow_mut().pending_view_line = if next == ViewMode::Preview {
            None
        } else {
            still.or(anchor)
        };
        self.remember_focused_mode();
        if next == ViewMode::Preview {
            // Прокрутит load_preview_page, когда в окне будет нужная страница.
            // Прокрутка сразу попадала в прежнюю страницу, и новая
            // открывалась с начала.
            let path = self.focused_path();
            let mut state = self.state.borrow_mut();
            state.preview_jump = anchor;
            state.mode_from = path.zip(anchor).map(|(path, line)| ModeFrom {
                path,
                line,
                page: None,
            });
        }
        self.apply_view_mode();
        if next == ViewMode::Edit && self.focused_path().is_some_and(|path| is_markdown(&path)) {
            self.refresh_render_now();
            if let Some(line) = still {
                self.place_anchor(line);
            } else if let Some(line) = anchor {
                // Страницу прокрутили: курсор переходит туда же, иначе первая
                // набранная буква вернула бы окно к старому месту.
                let beside = self.line_beside_table(line);
                self.place_cursor(self.focused_index(), beside, 0, false);
                self.place_anchor(line);
            }
        }
        self.save_session();
    }

    fn remember_focused_mode(&self) {
        let Some(path) = self.focused_path() else {
            return;
        };
        let mode = self.state.borrow().view_mode;
        self.state.borrow_mut().session.remember_mode(path, mode);
    }

    fn apply_saved_mode(&self) {
        if self.state.borrow().loading || self.state.borrow().browsing {
            return;
        }
        let Some(path) = self.focused_path() else {
            return;
        };
        let Some(mode) = self.state.borrow().session.mode_of(&path) else {
            return;
        };
        if self.state.borrow().view_mode != mode {
            self.state.borrow_mut().view_mode = mode;
        }
    }

    fn place_anchor(&self, line: u32) {
        let tick = self.state.borrow().mode_tick;
        let ctx = self.clone();
        let mut attempts = 0;
        // Переход в другой файл, пока ждём раскладку, отменяет прокрутку:
        // раньше она догоняла и прокручивала уже другой файл.
        let file = self.focused_path();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if ctx.state.borrow().mode_tick != tick || ctx.focused_path() != file {
                return glib::ControlFlow::Break;
            }
            attempts += 1;
            if ctx.scroll_editor_to_line(line) || attempts > 40 {
                if ctx.state.borrow().pending_view_line == Some(line) {
                    ctx.state.borrow_mut().pending_view_line = None;
                }
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn read_preview_anchor(&self, done: impl FnOnce(Option<u32>) + 'static) {
        let script = r#"(function(){
  var nodes = document.querySelectorAll('[id^="twl"]');
  if (!nodes.length || window.innerHeight < 1) return -1;
  var mark = window.innerHeight / 3;
  var pick = -1;
  var pickTop = -1e9;
  for (var i = 0; i < nodes.length; i++) {
    var top = nodes[i].getBoundingClientRect().top;
    if (top <= mark + 4 && top >= pickTop) {
      pickTop = top;
      pick = parseInt(nodes[i].id.slice(3), 10);
    }
  }
  if (pick < 0) pick = parseInt(nodes[0].id.slice(3), 10);
  return pick;
})()"#;
        self.eval_preview(script, move |value| {
            let line = value.and_then(|value| {
                let line = value.to_int32();
                (line >= 0).then_some(line as u32)
            });
            done(line);
        });
    }

    /// Переход к строке, видимый и в режиме «Просмотр». Раньше переход по
    /// ссылке на раздел ставил курсор только в скрытый редактор, и страница
    /// предпросмотра оставалась вверху.
    pub(super) fn reveal_line_in_preview(&self, line: u32, page_ready: bool) {
        if !self.preview_page_shown() {
            return;
        }
        self.state.borrow_mut().mode_from = None;
        let shown = {
            let state = self.state.borrow();
            !state.preview_loading
                && (page_ready
                    || state.preview_page.as_ref().map(|(path, _)| path)
                        == self.focused_path().as_ref())
        };
        if shown {
            self.scroll_preview_to_line(line, 0);
        } else {
            self.state.borrow_mut().preview_jump = Some(line);
        }
    }

    /// Страница встала на место после смены режима: запомнить, какую строку
    /// она сама считает стоящей на трети экрана.
    fn note_mode_place(&self) {
        let waiting = self
            .state
            .borrow()
            .mode_from
            .as_ref()
            .is_some_and(|from| from.page.is_none());
        if !waiting {
            return;
        }
        let ctx = self.clone();
        self.read_preview_anchor(move |line| {
            if let Some(from) = ctx.state.borrow_mut().mode_from.as_mut() {
                from.page = line;
            }
        });
    }

    fn scroll_preview_to_line(&self, line: u32, attempt: u8) {
        // Новая прокрутка отменяет повторы прежней.
        let tick = {
            let mut state = self.state.borrow_mut();
            if attempt == 0 {
                state.scroll_tick = state.scroll_tick.wrapping_add(1);
            }
            state.scroll_tick
        };
        let ctx = self.clone();
        let file = self.focused_path();
        let script = format!(
            r#"(function(){{
  var nodes = document.querySelectorAll('[id^="twl"]');
  if (document.readyState === 'loading') return 0;
  if (!nodes.length || window.innerHeight < 1) return 0;
  var want = {line};
  var pick = null;
  var pickLine = -1;
  for (var i = 0; i < nodes.length; i++) {{
    var n = parseInt(nodes[i].id.slice(3), 10);
    if (n <= want && n >= pickLine) {{ pick = nodes[i]; pickLine = n; }}
  }}
  if (!pick) return 0;
  var scroller = document.scrollingElement || document.documentElement;
  var mark = window.innerHeight / 3;
  var y = pick.getBoundingClientRect().top + scroller.scrollTop;
  var dest = Math.max(0, Math.round(y - mark));
  scroller.scrollTop = dest;
  return 1;
}})()"#
        );
        self.eval_preview(&script, move |value| {
            let placed = value.map(|value| value.to_int32() == 1).unwrap_or(false);
            if placed || attempt >= 60 {
                ctx.note_mode_place();
                return;
            }
            glib::timeout_add_local_once(Duration::from_millis(50), move || {
                if ctx.focused_path() == file && ctx.state.borrow().scroll_tick == tick {
                    ctx.scroll_preview_to_line(line, attempt + 1);
                }
            });
        });
    }

    fn eval_preview(
        &self,
        script: &str,
        done: impl FnOnce(Option<webkit6::javascriptcore::Value>) + 'static,
    ) {
        let preview = self.widgets.preview.clone();
        if let Some(settings) = WebViewExt::settings(&preview) {
            settings.set_enable_javascript(true);
        }
        // После вызова JS возвращается в то состояние, которое задала
        // страница (arm_preview), а не в запомненное перед вызовом: два
        // перекрывающихся вызова иначе оставляли JS включённым для чужой
        // заметки до следующей загрузки.
        let state = self.state.clone();
        preview.clone().evaluate_javascript(
            script,
            None,
            None,
            None::<&gio::Cancellable>,
            move |result| {
                if let Some(settings) = WebViewExt::settings(&preview) {
                    settings.set_enable_javascript(state.borrow().preview_js);
                }
                done(result.ok());
            },
        );
    }

    fn apply_view_mode(&self) {
        let _prof = crate::ui::prof::span("apply_view_mode");
        self.refresh_nav_path();
        self.sync_view_dropdown();
        let browsing = self.state.borrow().browsing;
        self.widgets.mode_button.set_visible(browsing);
        if browsing {
            self.widgets.content_stack.set_visible_child_name("folder");
            self.widgets
                .mode_button
                .set_icon_name("document-edit-symbolic");
            self.widgets
                .mode_button
                .set_tooltip_text(Some("Вернуться к файлу"));
            return;
        }
        // Просмотренная папка больше не нужна: её список держал память и
        // продолжал следить за каталогом.
        if self.widgets.folder_dir.file().is_some() {
            self.widgets.folder_dir.set_file(None::<&gio::File>);
        }
        let path = self.focused_path();
        if path.as_deref().is_some_and(kind::is_view_only) {
            let page = match path.as_deref().map(kind::shown) {
                Some(kind::Shown::Picture) => "picture",
                _ => "preview",
            };
            self.widgets.content_stack.set_visible_child_name(page);
            return;
        }
        let mode = self.state.borrow().view_mode;
        let show_preview = self.preview_page_shown();
        // Без открытого текстового файла набранное никуда не сохранится.
        let editable = mode == ViewMode::Edit
            && !self.any_table_cell_focused()
            && path.as_deref().is_some_and(kind::is_text);
        for view in &self.widgets.views {
            view.set_editable(editable);
            view.set_cursor_visible(editable);
            view.set_can_focus(editable || mode == ViewMode::Preview);
        }
        if show_preview {
            self.widgets.content_stack.set_visible_child_name("preview");
            self.refresh_preview_now();
        } else {
            self.widgets.content_stack.set_visible_child_name("edit");
        }
        self.apply_render_mode_chrome();
        self.sync_ask_chip();
    }

    /// apply_view_mode покажет и сам построит страницу предпросмотра.
    fn preview_page_shown(&self) -> bool {
        if self.state.borrow().browsing {
            return false;
        }
        let Some(path) = self.focused_path() else {
            return false;
        };
        if kind::is_view_only(&path) {
            return false;
        }
        self.state.borrow().view_mode == ViewMode::Preview
            && (is_markdown(&path)
                || matches!(kind::shown(&path), kind::Shown::Html | kind::Shown::Svg))
    }

    fn sync_view_dropdown(&self) {
        let mode = self.state.borrow().view_mode;
        let index = mode_dropdown_index(mode);
        if self.widgets.open_mode_dropdown.selected() != index {
            self.widgets.open_mode_dropdown.set_selected(index);
        }
        let path = self.focused_path();
        let switchable = path
            .as_deref()
            .is_some_and(|path| !kind::is_view_only(path));
        let (icon, tip) = match mode {
            ViewMode::Edit => ("view-reveal-symbolic", "Просмотр (Ctrl+E)"),
            ViewMode::Preview => ("document-edit-symbolic", "Редактирование (Ctrl+E)"),
        };
        self.widgets.view_toggle.set_icon_name(icon);
        self.widgets.view_toggle.set_tooltip_text(Some(tip));
        self.widgets.view_toggle.set_sensitive(switchable);
    }

    fn show_catalog_menu(&self, anchor: &gtk4::Button) {
        let popover = gtk4::Popover::new();
        popover.add_css_class("context-menu");
        popover.set_parent(anchor);
        popover.set_has_arrow(true);
        let menu = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let disk = menu_row("В проводнике");
        let popover_close = popover.clone();
        let ctx = self.clone();
        disk.connect_clicked(move |_| {
            ctx.reveal_focused(TreePlace::Disk);
            popover_close.popdown();
        });
        menu.append(&disk);
        let workspace = menu_row("В пространстве");
        let popover_close = popover.clone();
        let ctx = self.clone();
        workspace.connect_clicked(move |_| {
            ctx.reveal_focused(TreePlace::Workspace);
            popover_close.popdown();
        });
        menu.append(&workspace);
        let contents = menu_row("Содержимое каталога");
        let popover_close = popover.clone();
        let ctx = self.clone();
        contents.connect_clicked(move |_| {
            ctx.browse_focused();
            popover_close.popdown();
        });
        menu.append(&contents);
        popover.set_child(Some(&menu));
        popover.connect_closed(support::release_menu);
        popover.popup();
    }

    fn toggle_pin_file(&self, path: &Path) {
        if !path.is_file() {
            self.set_status("Закрепить можно только файл");
            return;
        }
        let pinned = {
            let mut state = self.state.borrow_mut();
            places::toggle_pin(&mut state.session.pinned_files, path.to_path_buf())
        };
        self.refresh_open_list();
        self.update_pin_button();
        self.save_session();
        self.set_status(if pinned {
            "Файл закреплён"
        } else {
            "Файл откреплён"
        });
    }

    fn update_pin_button(&self) {
        let path = self.focused_path();
        let pinned = path.as_ref().is_some_and(|path| {
            self.state
                .borrow()
                .session
                .pinned_files
                .iter()
                .any(|item| item == path)
        });
        self.widgets.pin_file_button.set_sensitive(path.is_some());
        if pinned {
            self.widgets
                .pin_file_button
                .add_css_class("suggested-action");
            self.widgets
                .pin_file_button
                .set_tooltip_text(Some("Открепить открытый файл"));
        } else {
            self.widgets
                .pin_file_button
                .remove_css_class("suggested-action");
            self.widgets
                .pin_file_button
                .set_tooltip_text(Some("Закрепить открытый файл"));
        }
    }

    fn jump_heading(&self, index: i32) {
        if index < 0 {
            return;
        }
        let line = self
            .state
            .borrow()
            .headings
            .get(index as usize)
            .map(|heading| heading.line);
        let Some(line) = line else {
            return;
        };
        let Some(path) = self.focused_path() else {
            return;
        };
        self.go(path, Some(line as u32));
    }

    fn refresh_outline(&self) {
        let _prof = crate::ui::prof::span("refresh_outline");
        let headings = self.outline_headings();
        if self.side_changed("outline", SideContent::Outline(headings.clone())) {
            fill_outline(&self.widgets.outline_list, &headings);
        }
        self.state.borrow_mut().headings = headings;
    }

    fn refresh_file_facts(&self) {
        let _prof = crate::ui::prof::span("refresh_file_facts");
        clear_box(&self.widgets.file_facts);
        let Some(path) = self.focused_path() else {
            return;
        };
        let text = self.buffer_text(&path);
        let dirty = self
            .state
            .borrow()
            .buffers
            .get(&path)
            .map(|entry| entry.dirty);
        for (title, value) in about_rows(&path, text.as_deref(), dirty) {
            self.widgets.file_facts.append(&fact_row(title, &value));
        }
    }

    fn outline_headings(&self) -> Vec<markdown::Heading> {
        let Some(path) = self.focused_path() else {
            return Vec::new();
        };
        if !is_markdown(&path) {
            return Vec::new();
        }
        let Some(text) = self.buffer_text(&path) else {
            return Vec::new();
        };
        markdown::headings(&text)
    }

    fn schedule_preview(&self) {
        self.schedule_side_and_preview();
        self.schedule_render();
    }

    /// Предпросмотр и боковые панели после правки, без перерисовки документа.
    fn schedule_side_and_preview(&self) {
        let tick = {
            let mut state = self.state.borrow_mut();
            state.preview_tick = state.preview_tick.wrapping_add(1);
            state.preview_tick
        };
        // Предпросмотр нужен быстро, но только когда он на экране.
        if self.state.borrow().view_mode == ViewMode::Preview {
            let ctx = self.clone();
            glib::timeout_add_local_once(Duration::from_millis(PREVIEW_MS), move || {
                if ctx.state.borrow().preview_tick != tick {
                    return;
                }
                ctx.refresh_preview_now();
            });
        }
        // Оглавление, сведения, теги и ссылки — после паузы в наборе.
        let side = {
            let mut state = self.state.borrow_mut();
            state.side_tick = state.side_tick.wrapping_add(1);
            state.side_tick
        };
        let ctx = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(SIDE_MS), move || {
            if ctx.state.borrow().side_tick != side {
                return;
            }
            ctx.refresh_outline();
            ctx.refresh_file_facts();
            ctx.refresh_side_panels();
        });
    }

    fn save_pdf(&self) {
        let Some(path) = self.focused_path() else {
            self.set_status("Нет открытого файла");
            return;
        };
        if !is_markdown(&path) {
            self.set_status("В PDF сохраняется файл Markdown");
            return;
        }
        let Some(text) = self.buffer_text(&path) else {
            self.set_status("Файл ещё не прочитан");
            return;
        };
        let (pin, files) = self.wiki_scope(&path, &text);
        let html = print_page(&markdown::render_html(
            &text,
            &path,
            pin.as_deref(),
            &files,
            &shell_link,
            "twmissing:",
        ));
        let base = path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("document");
        let dialog = gtk4::FileDialog::builder()
            .title("Сохранить PDF")
            .modal(true)
            .accept_label("Сохранить")
            .initial_name(format!("{stem}.pdf"))
            .build();
        dialog.set_initial_folder(Some(&gio::File::for_path(&base)));
        let ctx = self.clone();
        let window = self.widgets.window.clone();
        dialog.save(Some(&window), None::<&gio::Cancellable>, move |result| {
            let Ok(file) = result else {
                return;
            };
            let Some(dest) = file.path() else {
                return;
            };
            let dest = if dest.extension().is_some() {
                dest
            } else {
                dest.with_extension("pdf")
            };
            ctx.write_pdf(html, base, dest);
        });
    }

    fn write_pdf(&self, html: String, base: PathBuf, dest: PathBuf) {
        let web = offline_web_view();
        if let Some(settings) = WebViewExt::settings(&web) {
            settings.set_enable_javascript(false);
            settings.set_enable_javascript_markup(false);
            settings.set_print_backgrounds(true);
        }
        let host = gtk4::Window::builder()
            .transient_for(&self.widgets.window)
            .decorated(false)
            .default_width(794)
            .default_height(1123)
            .build();
        host.set_opacity(0.0);
        host.set_child(Some(&web));
        host.present();

        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        let ctx = self.clone();
        // Размеры картинок и уменьшенные копии — как в просмотре: страница
        // печати с огромными схемами занимала бы гигабайты.
        let html = prepare_images(&html, &base, text_workspace::pictures::size);
        let base_uri = folder_base_uri(&base);
        let host_failed = host.clone();
        web.connect_load_changed(move |web, event| {
            if event != webkit6::LoadEvent::Finished || started.replace(true) {
                return;
            }
            let settings = gtk4::PrintSettings::new();
            settings.set(gtk4::PRINT_SETTINGS_OUTPUT_FILE_FORMAT, Some("pdf"));
            settings.set(
                gtk4::PRINT_SETTINGS_OUTPUT_URI,
                Some(&gio::File::for_path(&dest).uri()),
            );
            settings.set_printer(&file_printer_name());
            let page = gtk4::PageSetup::new();
            page.set_paper_size(&gtk4::PaperSize::new(Some("iso_a4")));
            page.set_top_margin(16.0, gtk4::Unit::Mm);
            page.set_bottom_margin(16.0, gtk4::Unit::Mm);
            page.set_left_margin(16.0, gtk4::Unit::Mm);
            page.set_right_margin(16.0, gtk4::Unit::Mm);
            let operation = webkit6::PrintOperation::new(web);
            operation.set_print_settings(&settings);
            operation.set_page_setup(&page);
            let host_done = host.clone();
            let ctx_done = ctx.clone();
            let dest_done = dest.clone();
            let alive = std::rc::Rc::new(std::cell::RefCell::new(None));
            let alive_done = alive.clone();
            // finished приходит и после failed: сообщение об ошибке тут же
            // сменялось на «PDF сохранён».
            let failed = std::rc::Rc::new(std::cell::Cell::new(false));
            let failed_done = failed.clone();
            operation.connect_finished(move |_| {
                host_done.close();
                if !failed_done.get() {
                    ctx_done.set_status(&format!("PDF сохранён: {}", dest_done.display()));
                }
                alive_done.borrow_mut().take();
            });
            let host_failed = host.clone();
            let ctx_failed = ctx.clone();
            let alive_failed = alive.clone();
            operation.connect_failed(move |_, error| {
                failed.set(true);
                host_failed.close();
                ctx_failed.set_status(&format!("Не удалось сохранить PDF: {}", error.message()));
                alive_failed.borrow_mut().take();
            });
            *alive.borrow_mut() = Some(operation.clone());
            operation.print();
        });
        // Без этого при ошибке загрузки невидимое окно печати оставалось
        // навсегда, а пользователь не узнавал, что PDF не сохранён.
        let ctx_failed = self.clone();
        web.connect_load_failed(move |_, _, _, error| {
            host_failed.close();
            ctx_failed.set_status(&format!("Не удалось подготовить PDF: {}", error.message()));
            false
        });
        web.load_html(&html, Some(&base_uri));
    }

    fn refresh_preview_now(&self) {
        let _prof = crate::ui::prof::span("refresh_preview_now");
        let view_mode = self.state.borrow().view_mode;
        let Some(path) = self.focused_path() else {
            self.clear_picture();
            self.expect_preview("about:blank");
            self.widgets
                .preview
                .load_html("<p>Файл не открыт.</p>", None);
            return;
        };
        match kind::shown(&path) {
            kind::Shown::Picture => {
                pictures::show_file(&self.widgets.picture, &path);
                self.blank_preview();
                return;
            }
            kind::Shown::WebImage | kind::Shown::Pdf => {
                self.clear_picture();
                // Обновление списков или индекса не должно открывать PDF
                // заново с первой страницы и сбрасывать звук в начало.
                let page = (path.clone(), page_print(modified_time(&path)));
                if self.page_is_shown(&page) {
                    return;
                }
                self.arm_preview(matches!(kind::shown(&path), kind::Shown::Pdf));
                let uri = gio::File::for_path(&path).uri();
                self.expect_preview(&uri);
                self.mark_page(page);
                self.widgets.preview.load_uri(&uri);
                return;
            }
            kind::Shown::Audio | kind::Shown::Video => {
                self.clear_picture();
                let page = (path.clone(), page_print(modified_time(&path)));
                if self.page_is_shown(&page) {
                    return;
                }
                self.arm_preview(false);
                self.expect_preview(&gio::File::for_path(&path).uri());
                self.mark_page(page);
                self.widgets.preview.load_html(
                    &media_page(
                        &gio::File::for_path(&path).uri(),
                        matches!(kind::shown(&path), kind::Shown::Video),
                    ),
                    Some(&gio::File::for_path(&path).uri()),
                );
                return;
            }
            shown @ (kind::Shown::Svg | kind::Shown::Html) => {
                self.clear_picture();
                let Some(text) = self.buffer_text(&path) else {
                    return;
                };
                let page = (path.clone(), page_print(&text));
                if self.page_is_shown(&page) {
                    return;
                }
                self.arm_preview(false);
                let base = folder_base_uri(path.parent().unwrap_or_else(|| Path::new("/")));
                self.expect_preview(&base);
                self.mark_page(page);
                if matches!(shown, kind::Shown::Svg) {
                    self.widgets.preview.load_bytes(
                        &glib::Bytes::from(text.as_bytes()),
                        Some("image/svg+xml"),
                        Some("UTF-8"),
                        Some(&base),
                    );
                } else {
                    self.widgets.preview.load_html(&text, Some(&base));
                }
                return;
            }
            kind::Shown::Text => {}
        }
        self.clear_picture();
        if !is_markdown(&path) {
            self.expect_preview("about:blank");
            self.widgets.preview.load_html(
                "<p>Предпросмотр доступен для Markdown, HTML и SVG.</p>",
                None,
            );
            return;
        }
        if view_mode != ViewMode::Preview {
            // Страницу сейчас не видно, но звук и видео прежнего файла играли
            // бы дальше.
            let media = self
                .state
                .borrow()
                .preview_page
                .as_ref()
                .is_some_and(|(shown, _)| shown != &path && kind::is_view_only(shown));
            if media {
                self.blank_preview();
            }
            return;
        }
        let Some(text) = self.buffer_text(&path) else {
            return;
        };
        let (pin, files) = self.wiki_scope(&path, &text);
        let html = markdown::render_html(
            &text,
            &path,
            pin.as_deref(),
            &files,
            &shell_link,
            "twmissing:",
        );
        self.load_preview_page(&path, html);
    }

    /// Показать страницу заметки. Уже показанная не грузится заново, а после
    /// правки файла страница остаётся на том же месте.
    fn load_preview_page(&self, path: &Path, html: String) {
        use std::hash::{Hash, Hasher};
        let folder = path.parent().unwrap_or_else(|| Path::new("/"));
        let mut print = std::collections::hash_map::DefaultHasher::new();
        html.hash(&mut print);
        let html = prepare_images(&html, folder, |file| {
            let time = std::fs::metadata(file).and_then(|m| m.modified()).ok();
            time.hash(&mut print);
            text_workspace::pictures::size(file)
        });
        let page = (path.to_path_buf(), print.finish());
        let (same, same_file, jump) = {
            let state = self.state.borrow();
            let shown = state.preview_page.as_ref();
            (
                shown == Some(&page),
                shown.is_some_and(|(shown, _)| shown == path) && !state.preview_loading,
                state.preview_jump,
            )
        };
        if same {
            // Если страница ещё грузится, прокрутит обработчик загрузки.
            if !self.state.borrow().preview_loading {
                self.state.borrow_mut().preview_jump = None;
                if let Some(line) = jump {
                    self.scroll_preview_to_line(line, 0);
                }
            }
            return;
        }
        if same_file && jump.is_none() {
            let tick = {
                let mut state = self.state.borrow_mut();
                state.preview_load = state.preview_load.wrapping_add(1);
                state.preview_load
            };
            let ctx = self.clone();
            self.read_preview_anchor(move |line| {
                if ctx.state.borrow().preview_load != tick {
                    return;
                }
                if ctx.state.borrow().preview_jump.is_none() {
                    ctx.state.borrow_mut().preview_jump = line;
                }
                ctx.put_preview_page(page, &html);
            });
            return;
        }
        self.put_preview_page(page, &html);
    }

    fn put_preview_page(&self, page: (PathBuf, u64), html: &str) {
        self.arm_preview(false);
        // Каталог заметки как база: относительные картинки (![](pic.png))
        // находятся так же, как в редакторе. Без базы они не показывались.
        let folder = page.0.parent().unwrap_or_else(|| Path::new("/"));
        let base = folder_base_uri(folder);
        self.expect_preview(&base);
        self.mark_page(page);
        self.widgets.preview.load_html(html, Some(&base));
    }

    /// Теги, ссылки и граф текущего файла. Один вызов на переход или паузу в наборе.
    fn refresh_side_panels(&self) {
        let _prof = crate::ui::prof::span("refresh_side_panels");
        self.sync_open_tags();
        self.refresh_tag_chips();
        self.refresh_backlinks();
        self.relayout_graph();
    }

    fn expect_preview(&self, uri: &str) {
        let mut state = self.state.borrow_mut();
        state.preview_expect = Some(strip_fragment(uri).to_string());
        // Любая загрузка сменяет страницу заметки и отменяет отложенную.
        state.preview_page = None;
        state.preview_load = state.preview_load.wrapping_add(1);
    }

    /// Переход без клика допустим: это страница, которую загрузило приложение,
    /// или встроенный просмотрщик PDF.
    fn preview_expects(&self, uri: &str) -> bool {
        let uri = strip_fragment(uri);
        uri.starts_with("webkit-pdfjs-viewer:")
            || self.state.borrow().preview_expect.as_deref() == Some(uri)
    }

    fn page_is_shown(&self, page: &(PathBuf, u64)) -> bool {
        self.state.borrow().preview_page.as_ref() == Some(page)
    }

    /// Запомнить, что загружается. Вызывать после expect_preview.
    fn mark_page(&self, page: (PathBuf, u64)) {
        let mut state = self.state.borrow_mut();
        state.preview_page = Some(page);
        state.preview_loading = true;
    }

    fn arm_preview(&self, javascript: bool) {
        let Some(settings) = WebViewExt::settings(&self.widgets.preview) else {
            return;
        };
        self.state.borrow_mut().preview_js = javascript;
        settings.set_enable_javascript(javascript);
        settings.set_enable_javascript_markup(javascript);
    }

    fn clear_picture(&self) {
        pictures::clear_file(&self.widgets.picture);
    }

    fn blank_preview(&self) {
        self.arm_preview(false);
        self.expect_preview("about:blank");
        self.widgets.preview.load_html("<p></p>", None);
    }

    fn sync_open_tags(&self) {
        let _prof = crate::ui::prof::span("sync_open_tags");
        let Some(pin) = self.pin_path() else {
            return;
        };
        let gen = self.state.borrow().links_gen;
        // Только файлы, изменившиеся с прошлой синхронизации.
        let stale: Vec<(PathBuf, u64)> = self
            .state
            .borrow()
            .buffers
            .iter()
            .filter(|(path, _)| path.starts_with(&pin) && is_markdown(path))
            .filter(|(_, entry)| entry.tags_synced != Some((entry.rev.get(), gen)))
            .map(|(path, entry)| (path.clone(), entry.rev.get()))
            .collect();
        for (path, rev) in stale {
            let Some(text) = self.buffer_text(&path) else {
                continue;
            };
            let tags = markdown::extract_tags(&text);
            let mut state = self.state.borrow_mut();
            state.index.set_file_tags(&path, tags);
            if let Some(entry) = state.buffers.get_mut(&path) {
                entry.tags_synced = Some((rev, gen));
            }
        }
    }

    fn sync_open_links(&self) {
        let _prof = crate::ui::prof::span("sync_open_links");
        let Some(active) = self.pin_path() else {
            return;
        };
        let gen = self.state.borrow().links_gen;
        let stale: Vec<(PathBuf, u64)> = self
            .state
            .borrow()
            .buffers
            .iter()
            .filter(|(path, _)| is_markdown(path) && index::is_within(&active, path))
            .filter(|(_, entry)| entry.links_synced != Some((entry.rev.get(), gen)))
            .map(|(path, entry)| (path.clone(), entry.rev.get()))
            .collect();
        if stale.is_empty() {
            return;
        }
        let wiki_files = self.state.borrow().index.files.clone();
        for (path, rev) in stale {
            let Some(text) = self.buffer_text(&path) else {
                continue;
            };
            let targets = index::outgoing_targets(&text, &path, &active, &wiki_files);
            let mut state = self.state.borrow_mut();
            state.index.set_file_outgoing(&path, targets);
            if let Some(entry) = state.buffers.get_mut(&path) {
                entry.links_synced = Some((rev, gen));
            }
        }
    }

    fn outgoing_of_note(&self, path: &Path) -> Vec<PathBuf> {
        let _prof = crate::ui::prof::span("outgoing_of_note");
        let key = {
            let state = self.state.borrow();
            state
                .buffers
                .get(path)
                .map(|entry| (entry.rev.get(), state.links_gen))
        };
        if let Some((rev, gen)) = key {
            let cached = self.state.borrow().buffers.get(path).and_then(|entry| {
                entry
                    .outgoing_cache
                    .as_ref()
                    .filter(|(r, g, _)| *r == rev && *g == gen)
                    .map(|(_, _, list)| list.clone())
            });
            if let Some(list) = cached {
                return list;
            }
            let list = self.outgoing_of_note_uncached(path);
            if let Some(entry) = self.state.borrow_mut().buffers.get_mut(path) {
                entry.outgoing_cache = Some((rev, gen, list.clone()));
            }
            return list;
        }
        self.outgoing_of_note_uncached(path)
    }

    /// Для замеров: кеш исходящих совпадает с пересчётом, индекс знает те же
    /// ссылки, и связан ли `probe` с текущим файлом входящей ссылкой.
    pub(super) fn links_report(&self, probe: &Path) -> String {
        let Some(path) = self.focused_path() else {
            return "нет файла".into();
        };
        let cached = self.outgoing_of_note(&path);
        let fresh = self.outgoing_of_note_uncached(&path);
        let indexed = self.state.borrow().index.outgoing_of(&path).to_vec();
        let linked = self
            .state
            .borrow()
            .index
            .incoming_of(probe)
            .iter()
            .any(|item| item == &path);
        format!(
            "cache_ok {} index_ok {} out {} probe_linked {linked}",
            cached == fresh,
            indexed == fresh,
            fresh.len()
        )
    }

    /// Каталог и файлы, внутри которых ищутся вики-ссылки файла `path`: у файла
    /// из другого запиненного пространства они свои.
    fn wiki_scope(&self, path: &Path, text: &str) -> (Option<PathBuf>, Vec<PathBuf>) {
        let Some(active) = self.pin_path() else {
            return (None, Vec::new());
        };
        let state = self.state.borrow();
        let scope = index::link_scope(path, &active, &state.session.pins).to_path_buf();
        let files = if scope == active {
            state.index.files.clone()
        } else if text.contains("[[") {
            let known = state
                .scope_graph
                .as_ref()
                .filter(|(root, _)| root == &scope)
                .map(|(_, graph)| graph.files.clone());
            known.unwrap_or_else(|| index::markdown_in(&scope))
        } else {
            Vec::new()
        };
        (Some(scope), files)
    }

    /// Каждая ссылка проверяется на диске (stat), поэтому результат кешируется.
    fn outgoing_of_note_uncached(&self, path: &Path) -> Vec<PathBuf> {
        let Some(active) = self.pin_path() else {
            return Vec::new();
        };
        let cached = self.state.borrow().index.outgoing_of(path).to_vec();
        if !is_markdown(path) {
            return cached;
        }
        let text = match self.buffer_text(path) {
            Some(text) => text,
            None => match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(_) => return cached,
            },
        };
        let pins = self.state.borrow().session.pins.clone();
        let scope = index::link_scope(path, &active, &pins).to_path_buf();
        let wiki_files = if scope == active {
            self.state.borrow().index.files.clone()
        } else if text.contains("[[") {
            self.state
                .borrow()
                .scope_graph
                .as_ref()
                .filter(|(root, _)| root == &scope)
                .map(|(_, graph)| graph.files.clone())
                .unwrap_or_else(|| index::markdown_in(&scope))
        } else {
            Vec::new()
        };
        index::outgoing_targets(&text, path, &scope, &wiki_files)
    }

    /// Входящие — обратные рёбра того же графа, из которого взяты исходящие.
    /// Для файла вне активного пина граф строится по его запиненному каталогу.
    fn incoming_of_note(&self, path: &Path) -> Vec<PathBuf> {
        let _prof = crate::ui::prof::span("incoming_of_note");
        let Some(active) = self.pin_path() else {
            return Vec::new();
        };
        let pins = self.state.borrow().session.pins.clone();
        let scope = index::link_scope(path, &active, &pins).to_path_buf();
        if scope == active {
            return self.state.borrow().index.incoming_edges(path);
        }
        if !self.scope_graph_ready(&scope) {
            self.kick_scope_graph(&scope);
            return Vec::new();
        }
        self.overlay_scope_buffers(&scope);
        let edges = self
            .state
            .borrow()
            .scope_graph
            .as_ref()
            .filter(|(root, _)| root == &scope)
            .map(|(_, graph)| graph.incoming_edges(path))
            .unwrap_or_default();
        edges
    }

    fn scope_graph_ready(&self, scope: &Path) -> bool {
        self.state
            .borrow()
            .scope_graph
            .as_ref()
            .is_some_and(|(root, _)| root == scope)
    }

    fn kick_scope_graph(&self, scope: &Path) {
        {
            let state = self.state.borrow();
            if state.scope_building.as_deref() == Some(scope) {
                return;
            }
        }
        let scope = scope.to_path_buf();
        self.state.borrow_mut().scope_building = Some(scope.clone());
        self.set_status("Считаются входящие ссылки каталога");
        let (sender, receiver) = std::sync::mpsc::channel();
        let build_root = scope.clone();
        std::thread::spawn(move || {
            let _ = sender.send(index::build_index(&build_root));
        });
        let ctx = self.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            match receiver.try_recv() {
                Ok(built) => {
                    let mut state = ctx.state.borrow_mut();
                    if state.scope_building.as_deref() == Some(scope.as_path()) {
                        state.scope_building = None;
                        state.scope_graph = Some((scope.clone(), built));
                        state.links_gen += 1;
                    }
                    drop(state);
                    ctx.refresh_backlinks();
                    ctx.relayout_graph();
                    ctx.set_status("Входящие ссылки каталога готовы");
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    ctx.state.borrow_mut().scope_building = None;
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn overlay_scope_buffers(&self, scope: &Path) {
        let wiki_files = self
            .state
            .borrow()
            .scope_graph
            .as_ref()
            .filter(|(root, _)| root == scope)
            .map(|(_, graph)| graph.files.clone())
            .unwrap_or_default();
        let paths: Vec<PathBuf> = self
            .state
            .borrow()
            .buffers
            .keys()
            .filter(|path| is_markdown(path) && index::is_within(scope, path))
            .cloned()
            .collect();
        let linked: Vec<(PathBuf, Vec<PathBuf>)> = paths
            .into_iter()
            .filter_map(|path| {
                let text = self.buffer_text(&path)?;
                Some((
                    path.clone(),
                    index::outgoing_targets(&text, &path, scope, &wiki_files),
                ))
            })
            .collect();
        let mut state = self.state.borrow_mut();
        let Some((_, graph)) = state.scope_graph.as_mut() else {
            return;
        };
        for (path, targets) in linked {
            graph.set_file_outgoing(&path, targets);
        }
    }

    fn refresh_tag_chips(&self) {
        let _prof = crate::ui::prof::span("refresh_tag_chips");
        let wanted = self
            .focused_path()
            .filter(|path| is_markdown(path))
            .and_then(|path| self.buffer_text(&path))
            .map(|text| markdown::extract_tags(&text))
            .unwrap_or_default();
        let active = self.state.borrow().tag_query.clone();
        let same_tags = matches!(
            self.state.borrow().side_shown.get("tags"),
            Some(SideContent::Tags(shown, _)) if *shown == wanted
        );
        if !self.side_changed("tags", SideContent::Tags(wanted, active.clone())) {
            return;
        }
        // Сменился только выбранный тег: кнопки остаются, и список не
        // прокручивается к началу.
        if same_tags {
            let wanted = active.map(|tag| format!("#{tag}"));
            let mut child = self.widgets.tag_box.first_child();
            while let Some(item) = child {
                child = item.next_sibling();
                let button = item.first_child().and_downcast::<gtk4::Button>();
                if let Some(button) = button {
                    if wanted.is_some() && button.label().map(String::from) == wanted {
                        button.add_css_class("tag-chip-on");
                    } else {
                        button.remove_css_class("tag-chip-on");
                    }
                }
            }
            return;
        }
        self.widgets.tag_scroll.vadjustment().set_value(0.0);
        while let Some(child) = self.widgets.tag_box.first_child() {
            self.widgets.tag_box.remove(&child);
        }
        let Some(path) = self.focused_path() else {
            self.widgets.tag_scroll.set_visible(false);
            return;
        };
        if !is_markdown(&path) {
            self.widgets.tag_scroll.set_visible(false);
            return;
        }
        let Some(text) = self.buffer_text(&path) else {
            self.widgets.tag_scroll.set_visible(false);
            return;
        };
        let tags = markdown::extract_tags(&text);
        if tags.is_empty() {
            self.widgets.tag_scroll.set_visible(false);
            return;
        }
        let active = self.state.borrow().tag_query.clone();
        self.widgets.tag_scroll.set_visible(true);
        for tag in tags {
            let button = gtk4::Button::with_label(&format!("#{tag}"));
            button.add_css_class("flat");
            button.add_css_class("tag-chip");
            if active.as_deref() == Some(tag.as_str()) {
                button.add_css_class("tag-chip-on");
            }
            button.set_tooltip_text(Some("Показать файлы с этим тегом"));
            let ctx = self.clone();
            let chosen = tag.clone();
            button.connect_clicked(move |_| ctx.show_tag(&chosen));
            self.widgets.tag_box.append(&button);
        }
    }

    /// Запомнить, что показано в боковом списке `key`. `false` — то же самое
    /// уже показано, виджеты можно не перестраивать.
    fn side_changed(&self, key: &'static str, content: SideContent) -> bool {
        let mut state = self.state.borrow_mut();
        if state.side_shown.get(key) == Some(&content) {
            return false;
        }
        state.side_shown.insert(key, content);
        true
    }

    fn show_tag(&self, raw: &str) {
        let Some(tag) = markdown::canonical_tag(raw) else {
            return;
        };
        if self.pin_path().is_none() {
            self.set_status("Теги ищутся внутри запиненного каталога");
            return;
        }
        self.sync_open_tags();
        self.state.borrow_mut().tag_query = Some(tag.clone());
        self.show_panel("backlinks");
        self.refresh_backlinks();
        self.refresh_tag_chips();
        let count = self.state.borrow().backlinks.len();
        self.set_status(&format!("Тег #{tag}: {count}"));
    }

    fn refresh_backlinks(&self) {
        let _prof = crate::ui::prof::span("refresh_backlinks");
        self.sync_open_links();
        let tag_query = self.state.borrow().tag_query.clone();
        if let Some(tag) = tag_query {
            self.widgets.link_head.set_visible(true);
            self.widgets.link_clear.set_visible(true);
            self.widgets.backlink_list.set_visible(true);
            self.widgets.incoming_fold.set_visible(false);
            self.widgets.outgoing_fold.set_visible(false);
            self.widgets.link_caption.set_text(&format!("Тег #{tag}"));
            let files = self.state.borrow().index.files_with_tag(&tag).to_vec();
            // Список не перестраивается на каждой паузе в наборе.
            if !self.side_changed("tag_files", SideContent::Links(files.clone(), tag.clone())) {
                self.state.borrow_mut().backlinks = files;
                return;
            }
            clear_list(&self.widgets.backlink_list);
            if self.pin_path().is_none() {
                note_row(
                    &self.widgets.backlink_list,
                    "Теги ищутся внутри запиненного каталога",
                );
                self.state.borrow_mut().backlinks.clear();
                return;
            }
            if files.is_empty() {
                note_row(&self.widgets.backlink_list, "Упоминаний нет");
            } else {
                fill_path_rows(&self.widgets.backlink_list, &files);
            }
            self.state.borrow_mut().backlinks = files;
            return;
        }
        self.widgets.link_head.set_visible(false);
        self.widgets.backlink_list.set_visible(false);
        self.widgets.incoming_fold.set_visible(true);
        self.widgets.outgoing_fold.set_visible(true);
        let Some(path) = self.focused_path() else {
            self.widgets.incoming_fold.set_label(Some("Входящие"));
            self.widgets.outgoing_fold.set_label(Some("Исходящие"));
            self.fill_link_box(&self.widgets.incoming_list, &[], "Файл не открыт");
            self.fill_link_box(&self.widgets.outgoing_list, &[], "Файл не открыт");
            self.state.borrow_mut().backlinks.clear();
            return;
        };
        if self.pin_path().is_none() {
            self.widgets.incoming_fold.set_label(Some("Входящие"));
            self.widgets.outgoing_fold.set_label(Some("Исходящие"));
            self.fill_link_box(
                &self.widgets.incoming_list,
                &[],
                "Ссылки считаются внутри запиненного каталога",
            );
            self.fill_link_box(
                &self.widgets.outgoing_list,
                &[],
                "Ссылки считаются внутри запиненного каталога",
            );
            self.state.borrow_mut().backlinks.clear();
            return;
        }
        let incoming = self.incoming_of_note(&path);
        let outgoing = self.outgoing_of_note(&path);
        self.widgets
            .incoming_fold
            .set_label(Some(&format!("Входящие ({})", incoming.len())));
        self.widgets
            .outgoing_fold
            .set_label(Some(&format!("Исходящие ({})", outgoing.len())));
        let waiting = {
            let state = self.state.borrow();
            match (
                state.session.active_pin_path(),
                state.scope_building.clone(),
            ) {
                (Some(active), Some(building)) => {
                    index::link_scope(&path, active, &state.session.pins) == building.as_path()
                }
                _ => false,
            }
        };
        let incoming_empty = if incoming.is_empty() && waiting {
            "Считаются входящие ссылки"
        } else {
            "Входящих ссылок нет"
        };
        self.fill_link_box(&self.widgets.incoming_list, &incoming, incoming_empty);
        self.fill_link_box(
            &self.widgets.outgoing_list,
            &outgoing,
            "Исходящих ссылок нет",
        );
        self.state.borrow_mut().backlinks = incoming;
    }

    fn fill_link_box(&self, parent: &gtk4::Box, files: &[PathBuf], empty: &str) {
        let key = if *parent == self.widgets.incoming_list {
            "incoming"
        } else if *parent == self.widgets.outgoing_list {
            "outgoing"
        } else {
            "links"
        };
        if !self.side_changed(key, SideContent::Links(files.to_vec(), empty.to_string())) {
            return;
        }
        clear_box(parent);
        if files.is_empty() {
            let label = gtk4::Label::new(Some(empty));
            label.set_halign(gtk4::Align::Start);
            label.set_margin_start(8);
            label.set_margin_bottom(4);
            label.add_css_class("dim-label");
            parent.append(&label);
            return;
        }
        for path in files {
            let button = gtk4::Button::new();
            button.add_css_class("flat");
            button.add_css_class("link-row");
            let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            line.add_css_class("file-row");
            line.set_can_target(false);
            line.append(&file_icon(path));
            let label = gtk4::Label::new(Some(&file_label(path)));
            label.set_halign(gtk4::Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            line.append(&label);
            button.set_hexpand(true);
            button.set_child(Some(&line));
            button.set_tooltip_text(Some(&path.display().to_string()));
            let ctx = self.clone();
            let target = path.clone();
            button.connect_clicked(move |_| ctx.go(target.clone(), None));
            parent.append(&button);
        }
    }

    fn relayout_graph(&self) {
        let _prof = crate::ui::prof::span("relayout_graph");
        // Скрытый граф не считается: его построит показ панели.
        if !self.widgets.graph.is_mapped() {
            return;
        }
        let width = self.widgets.graph.width().max(280);
        let height = self.widgets.graph.height().max(160);
        let current = self.focused_path();
        let layout = {
            let state = self.state.borrow();
            let foreign = current.as_ref().and_then(|path| {
                let active = state.session.active_pin_path()?;
                let scope = index::link_scope(path, active, &state.session.pins);
                if scope == active {
                    None
                } else {
                    Some(scope.to_path_buf())
                }
            });
            let graph_index = foreign
                .as_ref()
                .and_then(|scope| {
                    state
                        .scope_graph
                        .as_ref()
                        .filter(|(root, _)| root == scope)
                        .map(|(_, graph)| graph)
                })
                .unwrap_or(&state.index);
            graph::layout(
                graph_index,
                current.as_deref(),
                f64::from(width),
                f64::from(height),
            )
        };
        self.state.borrow_mut().graph = layout;
        self.widgets.graph.queue_draw();
    }

    fn refresh_links(&self) {
        self.refresh_preview_now();
        self.refresh_side_panels();
    }

    fn schedule_search(&self) {
        let ctx = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(250), move || ctx.run_search());
    }

    fn run_search(&self) {
        let _prof = crate::ui::prof::span("run_search");
        let query = self.widgets.search_entry.text().to_string();
        let Some(pin) = self.pin_path() else {
            clear_list(&self.widgets.search_list);
            self.state.borrow_mut().search_hits.clear();
            self.set_status("Поиск доступен внутри запиненного каталога");
            return;
        };
        // Прежний обход больше не нужен: каждая пауза в наборе запускала
        // новый полный обход пространства, а старые шли до конца.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(old) = self.state.borrow_mut().search_stop.replace(stop.clone()) {
            old.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let hits = index::search_pin_until(&pin, &query, 200, &stop);
            if !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = sender.send((query, hits));
            }
        });
        let ctx = self.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            match receiver.try_recv() {
                Ok((query, hits)) => {
                    if ctx.widgets.search_entry.text().as_str() == query {
                        ctx.show_hits(hits);
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            }
        });
    }

    fn show_hits(&self, hits: Vec<index::SearchHit>) {
        clear_list(&self.widgets.search_list);
        if hits.is_empty() {
            let label = gtk4::Label::new(Some("Ничего не найдено"));
            label.set_halign(gtk4::Align::Start);
            self.widgets.search_list.append(&label);
        }
        for hit in &hits {
            let text = format!(
                "{}:{}  {}",
                file_label(&hit.path),
                hit.line + 1,
                hit.preview
            );
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            row.add_css_class("file-row");
            row.set_can_target(false);
            row.append(&file_icon(&hit.path));
            let label = gtk4::Label::new(Some(&text));
            label.set_halign(gtk4::Align::Start);
            label.set_hexpand(true);
            label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            row.append(&label);
            self.widgets.search_list.append(&row);
        }
        self.set_status(&format!("Найдено: {}", hits.len()));
        self.state.borrow_mut().search_hits = hits;
    }

    fn reindex(&self) {
        let _prof = crate::ui::prof::span("reindex");
        // Прежний обход больше не нужен, в том числе когда пространств не осталось.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(old) = self.state.borrow_mut().index_stop.replace(stop.clone()) {
            old.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(pin) = self.pin_path() else {
            {
                let mut state = self.state.borrow_mut();
                state.index = index::LinkIndex::default();
                state.index_gen = state.index_gen.wrapping_add(1);
                state.links_gen += 1;
            }
            self.refresh_links();
            return;
        };
        let gen = {
            let mut state = self.state.borrow_mut();
            state.index_gen = state.index_gen.wrapping_add(1);
            // Сменился пин или пересобирается индекс: кеши ссылок устарели.
            state.links_gen += 1;
            state.index_gen
        };
        self.set_status("Строится индекс пространства");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let reachable = pin.is_dir();
            if let Some(built) = index::build_index_until(&pin, &stop) {
                let _ = sender.send((built, reachable));
            }
        });
        let ctx = self.clone();
        glib::timeout_add_local(Duration::from_millis(150), move || {
            match receiver.try_recv() {
                Ok((built, reachable)) => {
                    if ctx.state.borrow().index_gen == gen {
                        let truncated = built.truncated;
                        ctx.state.borrow_mut().index = built;
                        ctx.state.borrow_mut().links_gen += 1;
                        ctx.refresh_links();
                        if !reachable {
                            ctx.set_status(
                                "Каталог пространства недоступен. Подключите его и выберите пространство снова",
                            );
                        } else if truncated {
                            ctx.set_status("Индекс обрезан: слишком много Markdown-файлов");
                        } else {
                            if text_workspace::sandbox::disabled() {
                                ctx.set_status(
                                    "Индекс пространства готов. Песочница предпросмотра выключена: \
                                     bwrap здесь не работает (поставьте пакет: install_ubuntu.sh --system)",
                                );
                            } else {
                                ctx.set_status("Индекс пространства готов");
                            }
                        }
                    }
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            }
        });
    }

    fn handle_uri(&self, uri: &glib::GString, decision: &webkit6::PolicyDecision) -> bool {
        if let Some(rest) = uri.strip_prefix("twopen:") {
            decision.ignore();
            let (encoded, line) = match rest.split_once('?') {
                Some((path, query)) => {
                    let line = query
                        .strip_prefix("line=")
                        .and_then(|value| value.parse::<u32>().ok());
                    (path, line)
                }
                None => (rest, None),
            };
            if let Some(path) = markdown::decode_path(encoded) {
                self.go(PathBuf::from(path), line);
            }
            return true;
        }
        if let Some(rest) = uri.strip_prefix("twpick:") {
            decision.ignore();
            if let Some(name) = markdown::decode_path(rest) {
                self.pick_wiki(&name);
            }
            return true;
        }
        if let Some(rest) = uri.strip_prefix("twtag:") {
            decision.ignore();
            if let Some(tag) = markdown::decode_path(rest) {
                self.show_tag(&tag);
            }
            return true;
        }
        if let Some(rest) = uri.strip_prefix("twmissing:") {
            decision.ignore();
            let name = markdown::decode_path(rest).unwrap_or_else(|| rest.to_string());
            self.look_again(&name);
            return true;
        }
        if uri.starts_with("http:") || uri.starts_with("https:") || uri.starts_with("file:") {
            decision.ignore();
            self.set_status("Внешние ссылки не открываются");
            return true;
        }
        false
    }

    fn pick_wiki(&self, name: &str) {
        // Раздел ссылки: [[Заметка#Раздел]], [[Заметка#^блок]], [[#Раздел]].
        let parts = markdown::wiki_parts(name);
        let fragment = parts
            .as_ref()
            .and_then(|parts| parts.fragment)
            .map(str::to_string);
        let line_in = |path: &Path| -> Option<u32> {
            let fragment = fragment.as_deref()?;
            let text = self
                .buffer_text(path)
                .or_else(|| std::fs::read_to_string(path).ok())?;
            markdown::fragment_line(&text, fragment).map(|line| line as u32)
        };
        if parts.as_ref().is_some_and(|parts| parts.target.is_empty()) {
            let Some(path) = self.focused_path() else {
                return;
            };
            match line_in(&path) {
                Some(line) => self.go(path, Some(line)),
                None => self.set_status(&format!("Раздел «{name}» в этом файле не найден")),
            }
            return;
        }
        let here = self.focused_path().unwrap_or_default();
        let (Some(pin), files) = self.wiki_scope(&here, "[[") else {
            self.set_status("Вики-ссылки работают внутри запиненного пространства");
            return;
        };
        let matches = markdown::resolve_wiki(name, &pin, &files);
        match matches.as_slice() {
            [only] => self.go(only.clone(), line_in(only)),
            [] => self.look_again(name),
            many => self.show_pick(name, many),
        }
    }

    /// Файл мог появиться после обхода: проверить диск ещё раз, в фоне.
    fn look_again(&self, name: &str) {
        self.set_status(&format!("Файл «{name}» не найден в пространстве"));
        let here = self.focused_path().unwrap_or_default();
        let Some(active) = self.pin_path() else {
            return;
        };
        let scope = {
            let state = self.state.borrow();
            index::link_scope(&here, &active, &state.session.pins).to_path_buf()
        };
        let name = name.to_string();
        let ctx = self.clone();
        glib::spawn_future_local(async move {
            let (root, wanted) = (scope.clone(), name.clone());
            let found = gio::spawn_blocking(move || {
                markdown::resolve_wiki(&wanted, &root, &index::markdown_in(&root))
            })
            .await
            .unwrap_or_default();
            if ctx.focused_path().unwrap_or_default() != here {
                return;
            }
            if let [only] = found.as_slice() {
                ctx.go(only.clone(), None);
            }
        });
    }

    fn show_pick(&self, name: &str, matches: &[PathBuf]) {
        let dialog = gtk4::Window::builder()
            .transient_for(&self.widgets.window)
            .modal(true)
            .title(format!("Несколько файлов «{name}»"))
            .default_width(480)
            .default_height(320)
            .build();
        let list = gtk4::ListBox::new();
        for path in matches {
            let label = gtk4::Label::new(Some(&path.display().to_string()));
            label.set_halign(gtk4::Align::Start);
            list.append(&label);
        }
        let ctx = self.clone();
        let paths = matches.to_vec();
        let dialog_close = dialog.downgrade();
        list.connect_row_activated(move |_, row| {
            let index = row.index();
            if let Some(path) = paths.get(index as usize).cloned() {
                ctx.go(path, None);
                if let Some(dialog) = dialog_close.upgrade() {
                    dialog.close();
                }
            }
        });
        dialog.set_child(Some(&scrolled(&list)));
        dialog.present();
    }

    /// Показать панель по команде. Свёрнутая сторона разворачивается: раньше
    /// команда меню при свёрнутых панелях ничего не показывала.
    fn show_panel(&self, id: &str) {
        self.select_panel(id);
        let Some(spec) = seams::panels().iter().find(|panel| panel.id == id) else {
            return;
        };
        let (loading, nav_open, info_open) = {
            let state = self.state.borrow();
            (
                state.loading,
                state.session.nav_open,
                state.session.info_open,
            )
        };
        if loading {
            return;
        }
        match spec.side {
            seams::PanelSide::Left if !nav_open => self.expand_nav(),
            seams::PanelSide::Right if !info_open => self.expand_info(),
            _ => {}
        }
        if id == "search" {
            self.widgets.search_entry.grab_focus();
        }
    }

    /// Выбрать вкладку, не разворачивая свёрнутую сторону.
    fn select_panel(&self, id: &str) {
        let Some(spec) = seams::panels().iter().find(|panel| panel.id == id) else {
            return;
        };
        let notebook = match spec.side {
            seams::PanelSide::Left => &self.widgets.left_notebook,
            seams::PanelSide::Right => &self.widgets.right_notebook,
        };
        let Some(index) = notebook_index_of(notebook, id) else {
            return;
        };
        notebook.set_current_page(Some(index));
    }

    fn show_find(&self) {
        if self
            .focused_path()
            .is_some_and(|path| kind::is_view_only(&path))
        {
            self.set_status("В этом файле нечего искать: он только для просмотра");
            return;
        }
        self.change_view_mode(ViewMode::Edit);
        self.widgets.find_bar.set_visible(true);
        self.widgets.find_entry.grab_focus();
    }

    fn hide_find(&self) {
        self.widgets.find_bar.set_visible(false);
        if !self.focus_active_cell() {
            self.focused_view().grab_focus();
        }
    }

    /// F3 и Shift+F3: продолжить поиск, не возвращаясь в строку поиска.
    fn find_again(&self, forward: bool) {
        if self.widgets.find_entry.text().is_empty() {
            self.show_find();
            return;
        }
        if self.state.borrow().view_mode != ViewMode::Edit || self.state.borrow().browsing {
            self.show_find();
            return;
        }
        self.find_move(forward);
    }

    fn find_move(&self, forward: bool) {
        // Пока ищут из строки поиска, фокус остаётся в ней. Раньше он уходил
        // в текст, где найденное слово выделено, и следующий Enter его стирал.
        let typing = gtk4::prelude::RootExt::focus(&self.widgets.window)
            .is_some_and(|focus| focus.is_ancestor(&self.widgets.find_entry));
        self.find_step(forward);
        if typing {
            self.widgets.find_entry.grab_focus();
        }
    }

    fn find_step(&self, forward: bool) {
        let query = self.widgets.find_entry.text().to_string();
        if query.is_empty() {
            return;
        }
        let view = self.focused_view();
        let buffer = view.buffer();
        let flags = gtk4::TextSearchFlags::CASE_INSENSITIVE | gtk4::TextSearchFlags::TEXT_ONLY;
        let rendered = self.editing_markdown();
        // После совпадения в таблице курсор стоит на якоре таблицы, а поиск
        // продолжается с её конца (иначе он снова находил то же место).
        let resume = buffer
            .mark("tw-find-resume")
            .filter(|_| forward && self.any_table_cell_focused())
            .map(|mark| buffer.iter_at_mark(&mark));
        if self.any_table_cell_focused() {
            self.deactivate_table_cells();
        }
        let (start, end) = buffer.selection_bounds().unwrap_or_else(|| {
            let iter = buffer.iter_at_offset(buffer.cursor_position().max(0));
            (iter, iter)
        });
        let from_forward = resume.unwrap_or(end);
        let search = |flags: gtk4::TextSearchFlags| {
            if forward {
                from_forward
                    .forward_search(&query, flags, None)
                    .or_else(|| buffer.start_iter().forward_search(&query, flags, None))
            } else {
                start
                    .backward_search(&query, flags, None)
                    .or_else(|| buffer.end_iter().backward_search(&query, flags, None))
            }
        };
        // В отрисованном Markdown исходник таблиц и знаки разметки скрыты.
        // Раньше совпадение в скрытом исходнике выделялось невидимо, курсор
        // включал ячейку (0,0), и следующий поиск находил то же место снова.
        // Теперь: ближайшее видимое совпадение, а если раньше него есть
        // совпадение в таблице — открывается ячейка с ним.
        let visible = if rendered {
            search(flags | gtk4::TextSearchFlags::VISIBLE_ONLY)
        } else {
            search(flags)
        };
        if rendered {
            if let Some((hit, _)) = search(flags) {
                let earlier = match &visible {
                    None => true,
                    Some((v, _)) => {
                        let wrapped_v = if forward {
                            v < &from_forward
                        } else {
                            v > &start
                        };
                        let wrapped_h = if forward {
                            hit < from_forward
                        } else {
                            hit > start
                        };
                        match (wrapped_h, wrapped_v) {
                            (false, true) => true,
                            (true, false) => false,
                            _ => {
                                if forward {
                                    hit < *v
                                } else {
                                    hit > *v
                                }
                            }
                        }
                    }
                };
                if earlier && self.open_find_hit_in_table(&buffer, &hit) {
                    return;
                }
            }
        }
        if let Some((mut match_start, match_end)) = visible {
            buffer.select_range(&match_start, &match_end);
            view.scroll_to_iter(&mut match_start, 0.1, true, 0.0, 0.3);
            view.grab_focus();
        } else {
            self.set_status("Совпадений нет");
        }
    }

    fn quick_open(&self) {
        let Some(pin) = self.pin_path() else {
            self.set_status("Быстрый переход работает внутри запиненного пространства");
            return;
        };
        // Обход каталога — в фоне: на большом пространстве (до 20 000 файлов)
        // он держал окно, пока не закончится. Список заполняется, когда готов.
        let files: Rc<RefCell<Option<Vec<PathBuf>>>> = Rc::new(RefCell::new(None));
        let dialog = gtk4::Window::builder()
            .transient_for(&self.widgets.window)
            .modal(true)
            .title("Перейти к файлу")
            .default_width(560)
            .default_height(420)
            .build();
        let entry = gtk4::SearchEntry::new();
        entry.set_placeholder_text(Some("Имя или часть пути"));
        let list = gtk4::ListBox::new();
        list.add_css_class("navigation-sidebar");
        let shown = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
        // Слабые ссылки: поле держало обработчик, обработчик — поле и окно, и
        // каждый Ctrl+P оставлял в памяти весь список файлов.
        let refill: Rc<dyn Fn()> = Rc::new({
            let files = files.clone();
            let list = list.downgrade();
            let shown = shown.clone();
            let entry = entry.downgrade();
            move || {
                let (Some(list), Some(entry)) = (list.upgrade(), entry.upgrade()) else {
                    return;
                };
                clear_list(&list);
                let files = files.borrow();
                let Some(files) = files.as_ref() else {
                    list.append(&dim_row("Читаю список файлов…"));
                    return;
                };
                let query = entry.text().to_lowercase();
                let mut next = Vec::new();
                for path in files {
                    let text = path.display().to_string().to_lowercase();
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if !query.is_empty() && !name.contains(&query) && !text.contains(&query) {
                        continue;
                    }
                    let label = gtk4::Label::new(Some(&path.display().to_string()));
                    label.set_halign(gtk4::Align::Start);
                    label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                    list.append(&label);
                    next.push(path.clone());
                    if next.len() == 80 {
                        break;
                    }
                }
                if next.is_empty() {
                    list.append(&dim_row("Ничего не найдено"));
                }
                *shown.borrow_mut() = next;
            }
        });
        refill();
        let refill_changed = refill.clone();
        entry.connect_search_changed(move |_| refill_changed());
        let walk = gio::spawn_blocking(move || index::list_text_files(&pin));
        let refill_ready = refill.clone();
        glib::spawn_future_local(async move {
            if let Ok(found) = walk.await {
                *files.borrow_mut() = Some(found);
                refill_ready();
            }
        });
        let ctx = self.clone();
        let shown_activate = shown.clone();
        let dialog_activate = dialog.downgrade();
        entry.connect_activate(move |_| {
            let path = shown_activate.borrow().first().cloned();
            if let Some(path) = path {
                ctx.go(path, None);
                if let Some(dialog) = dialog_activate.upgrade() {
                    dialog.close();
                }
            }
        });
        let ctx = self.clone();
        let dialog_row = dialog.downgrade();
        list.connect_row_activated(move |_, row| {
            let index = row.index();
            if index < 0 {
                return;
            }
            let path = shown.borrow().get(index as usize).cloned();
            if let Some(path) = path {
                ctx.go(path, None);
                if let Some(dialog) = dialog_row.upgrade() {
                    dialog.close();
                }
            }
        });
        let box_ = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        box_.set_margin_top(8);
        box_.set_margin_bottom(8);
        box_.set_margin_start(8);
        box_.set_margin_end(8);
        box_.append(&entry);
        box_.append(&scrolled(&list));
        dialog.set_child(Some(&box_));
        // Список на 20 000 путей освобождён, но malloc сам его не отдаёт.
        dialog.connect_destroy(|_| {
            glib::timeout_add_local_once(Duration::from_millis(500), support::release_freed_memory);
        });
        dialog.present();
        entry.grab_focus();
    }

    fn set_nav_pinned(&self, pinned: bool) {
        if self.state.borrow().session.nav_pinned == pinned {
            self.apply_nav_dock();
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.session.nav_pinned = pinned;
            state.session.nav_open = pinned;
        }
        self.apply_nav_dock();
        self.save_session();
    }

    fn fold_nav(&self) {
        self.state.borrow_mut().session.nav_open = false;
        self.apply_nav_dock();
        self.save_session();
    }

    fn expand_nav(&self) {
        self.state.borrow_mut().session.nav_open = true;
        self.apply_nav_dock();
        self.save_session();
    }

    fn apply_nav_dock(&self) {
        let (open, pinned, width) = {
            let session = &self.state.borrow().session;
            (session.nav_open, session.nav_pinned, session.nav_width)
        };
        self.widgets.nav_pin.set_active(pinned);
        self.widgets.nav_rail_pin.set_active(pinned);
        self.widgets.nav_fold.set_sensitive(true);
        if open {
            self.widgets.nav_fold.set_icon_name("pan-start-symbolic");
            self.widgets
                .nav_fold
                .set_tooltip_text(Some("Свернуть навигацию"));
        } else {
            self.widgets.nav_fold.set_icon_name("pan-end-symbolic");
            self.widgets
                .nav_fold
                .set_tooltip_text(Some("Развернуть навигацию"));
        }
        self.widgets.left_notebook.set_visible(open);
        self.widgets.nav_rail.set_visible(false);
        self.widgets.activity_bar.set_visible(true);
        // Минимальная ширина — это width-request, а не текущая.
        // shrink выключен: ниже минимума панель не сдвигается за край окна.
        self.widgets.main_paned.set_shrink_start_child(false);
        // Навигация не растёт и не сжимается вместе с окном (см. сборку main).
        self.widgets.main_paned.set_resize_start_child(false);
        if let Some(shell) = self
            .widgets
            .left_notebook
            .parent()
            .and_then(|column| column.parent())
        {
            shell.set_width_request(if open {
                session::NAV_MIN_WIDTH + session::ACTIVITY_WIDTH
            } else {
                session::ACTIVITY_WIDTH
            });
        }
        if open {
            self.widgets
                .left_notebook
                .set_width_request(session::NAV_MIN_WIDTH);
            self.place_paned(
                &self.widgets.main_paned,
                width.clamp(
                    session::NAV_MIN_WIDTH + session::ACTIVITY_WIDTH,
                    session::NAV_MAX_WIDTH,
                ),
            );
        } else {
            self.widgets.left_notebook.set_width_request(-1);
            self.place_paned(&self.widgets.main_paned, session::ACTIVITY_WIDTH);
        }
        self.sync_activity();
        self.refresh_nav_path();
    }

    fn sync_activity(&self) {
        let id = self.state.borrow().session.left_panel.clone();
        for button in &self.widgets.activity_buttons {
            if button.widget_name().as_str() == id {
                button.add_css_class("activity-on");
            } else {
                button.remove_css_class("activity-on");
            }
        }
    }

    fn watch_tree_directory(&self, list: &gtk4::ListView) {
        let ctx = self.clone();
        let click = gtk4::GestureClick::new();
        click.set_button(gtk4::gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Bubble);
        click.connect_released(move |gesture, _, _, _| {
            let Some(list) = gesture
                .widget()
                .and_then(|widget| widget.downcast::<gtk4::ListView>().ok())
            else {
                return;
            };
            ctx.remember_tree_directory(&list);
        });
        list.add_controller(click);
        let ctx = self.clone();
        list.connect_activate(move |list, _| ctx.remember_tree_directory(list));
    }

    fn remember_tree_directory(&self, list: &gtk4::ListView) {
        let Some(dir) = tree_directory(list) else {
            return;
        };
        self.state.borrow_mut().nav_dir = Some(dir);
        self.refresh_nav_path();
    }

    /// Каталог левой панели: выбранная строка дерева, иначе каталог открытого файла.
    fn refresh_nav_path(&self) {
        self.fill_nav_path(false);
    }

    fn fill_nav_path(&self, overwrite_edit: bool) {
        let (open, panel) = {
            let session = &self.state.borrow().session;
            (session.nav_open, session.left_panel.clone())
        };
        if !open {
            self.widgets.nav_path.set_visible(false);
            return;
        }
        let (text, tip) = match panel.as_str() {
            "disk" => {
                let text = self.disk_directory().display().to_string();
                (text.clone(), Some(text))
            }
            "workspace" => match self.workspace_directory() {
                Some(path) => {
                    let text = path.display().to_string();
                    (text.clone(), Some(text))
                }
                None => ("Пространство не выбрано".to_string(), None),
            },
            "notes" => {
                let text = text_workspace::notes::notes_dir().display().to_string();
                (text.clone(), Some(text))
            }
            _ => {
                self.widgets.nav_path.set_visible(false);
                return;
            }
        };
        self.fill_nav_path_value(text, tip, overwrite_edit);
    }

    fn fill_nav_path_value(&self, text: String, tip: Option<String>, overwrite_edit: bool) {
        self.widgets.nav_path.set_visible(true);
        self.widgets.nav_path.set_tooltip_text(tip.as_deref());
        // Фокус у внутреннего поля, поэтому has_focus() всегда был false, и
        // набираемый путь затирался.
        let typing = self
            .widgets
            .nav_path
            .state_flags()
            .contains(gtk4::StateFlags::FOCUS_WITHIN);
        if !overwrite_edit && typing {
            return;
        }
        if self.widgets.nav_path.text().as_str() != text {
            self.widgets.nav_path.set_text(&text);
        }
    }

    fn submit_nav_path(&self) {
        let raw = self.widgets.nav_path.text().to_string();
        let path = expand_typed_path(&raw);
        if path.as_os_str().is_empty() {
            self.set_status("Введите путь");
            return;
        }
        if path.is_file() {
            self.go(path, None);
            return;
        }
        if !path.is_dir() {
            self.set_status("Нет такого пути");
            return;
        }
        let panel = self.state.borrow().session.left_panel.clone();
        match panel.as_str() {
            "workspace" => {
                if let Some(pin) = self.pin_path() {
                    if path.starts_with(&pin) {
                        self.state.borrow_mut().nav_dir = Some(path.clone());
                        self.open_space_tree();
                        if let Some(list) = self.widgets.workspace_list.borrow().clone() {
                            reveal_in_tree(list, pin, path.clone(), self.tree_notice());
                        }
                        self.show_folder(path);
                        self.refresh_nav_path();
                        return;
                    }
                }
                self.show_panel("disk");
                self.go_disk_directory(path);
            }
            "notes" => {
                let notes = text_workspace::notes::notes_dir();
                if path == notes || path.starts_with(&notes) {
                    self.state.borrow_mut().nav_dir = Some(path);
                    self.refresh_notes();
                    self.refresh_nav_path();
                    return;
                }
                self.show_panel("disk");
                self.go_disk_directory(path);
            }
            _ => self.go_disk_directory(path),
        }
    }

    fn go_disk_directory(&self, path: PathBuf) {
        self.show_panel("disk");
        self.state.borrow_mut().nav_dir = Some(path.clone());
        if let Some(list) = self.widgets.disk_list.borrow().clone() {
            reveal_in_tree(list, PathBuf::from("/"), path.clone(), self.tree_notice());
        }
        self.show_folder(path);
        self.refresh_nav_path();
    }

    fn disk_directory(&self) -> PathBuf {
        if let Some(dir) = self.state.borrow().nav_dir.clone() {
            return dir;
        }
        if self.state.borrow().browsing {
            if let Some(dir) = self.widgets.folder_dir.file().and_then(|file| file.path()) {
                return dir;
            }
        }
        if let Some(dir) = self
            .focused_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
        {
            if !dir.as_os_str().is_empty() {
                return dir;
            }
        }
        PathBuf::from("/")
    }

    fn workspace_directory(&self) -> Option<PathBuf> {
        let pin = self.pin_path()?;
        if let Some(dir) = self.state.borrow().nav_dir.clone() {
            if dir.starts_with(&pin) {
                return Some(dir);
            }
        }
        if let Some(dir) = self
            .focused_path()
            .and_then(|path| path.parent().map(Path::to_path_buf))
        {
            if dir.starts_with(&pin) {
                return Some(dir);
            }
        }
        Some(pin)
    }

    fn nav_floor(&self, paned: &gtk4::Paned) -> i32 {
        let content = paned
            .start_child()
            .map(|child| child.measure(gtk4::Orientation::Horizontal, -1).0)
            .unwrap_or(session::NAV_MIN_WIDTH);
        content.clamp(session::NAV_MIN_WIDTH, session::NAV_MAX_WIDTH)
    }

    fn info_floor(&self, paned: &gtk4::Paned) -> i32 {
        let content = paned
            .end_child()
            .map(|child| child.measure(gtk4::Orientation::Horizontal, -1).0)
            .unwrap_or(session::INFO_MIN_WIDTH);
        content.clamp(session::INFO_MIN_WIDTH, 480)
    }

    fn set_info_pinned(&self, pinned: bool) {
        if self.state.borrow().session.info_pinned == pinned {
            self.apply_info_dock();
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.session.info_pinned = pinned;
            state.session.info_open = pinned;
        }
        self.apply_info_dock();
        self.save_session();
    }

    fn fold_info(&self) {
        self.state.borrow_mut().session.info_open = false;
        self.apply_info_dock();
        self.save_session();
    }

    fn expand_info(&self) {
        self.state.borrow_mut().session.info_open = true;
        self.apply_info_dock();
        self.save_session();
    }

    fn apply_info_dock(&self) {
        let (open, pinned, width) = {
            let session = &self.state.borrow().session;
            (session.info_open, session.info_pinned, session.info_width)
        };
        let end = if open {
            width.clamp(session::INFO_MIN_WIDTH, 480)
        } else {
            session::DOCK_RAIL_WIDTH
        };
        self.widgets.info_pin.set_active(pinned);
        self.widgets.info_rail_pin.set_active(pinned);
        self.widgets.info_fold.set_sensitive(true);
        self.widgets.doc_side.set_visible(open);
        self.widgets.info_rail.set_visible(!open);
        self.widgets.doc_side.set_hexpand(open);
        self.widgets.doc_side.set_halign(gtk4::Align::Fill);
        self.widgets
            .doc_side
            .set_width_request(if open { session::INFO_MIN_WIDTH } else { -1 });
        if let Some(shell) = self.widgets.doc_side.parent() {
            shell.set_hexpand(open);
            shell.set_halign(gtk4::Align::Fill);
            shell.set_overflow(gtk4::Overflow::Hidden);
            shell.set_width_request(if open { session::INFO_MIN_WIDTH } else { end });
        }
        let paned = self.widgets.right_paned.clone();
        paned.set_resize_start_child(true);
        // Блок «О файле» держит свою ширину при изменении окна.
        paned.set_resize_end_child(false);
        paned.set_shrink_end_child(false);
        let total = paned.width();
        if total > end + 200 {
            self.place_paned(&paned, total - end);
        }
    }

    /// Сдвиг разделителя вызван изменением ширины окна, а не перетаскиванием.
    fn window_moved_divider(&self, paned: &gtk4::Paned, main: bool) -> bool {
        let total = paned.width();
        let mut state = self.state.borrow_mut();
        let last = if main {
            &mut state.main_total
        } else {
            &mut state.right_total
        };
        let moved = *last != total;
        *last = total;
        moved
    }

    fn schedule_dock_restore(&self) {
        if self.state.borrow().loading || self.state.borrow().dock_restore {
            return;
        }
        self.state.borrow_mut().dock_restore = true;
        let ctx = self.clone();
        // Не во время раскладки: позицию меняем после неё.
        glib::idle_add_local_once(move || {
            ctx.state.borrow_mut().dock_restore = false;
            ctx.restore_dock_widths();
        });
    }

    /// Вернуть боковым панелям сохранённую ширину. Если места меньше,
    /// GTK сам ограничит позицию минимумами соседей; ширина в сессии
    /// при этом не меняется.
    fn restore_dock_widths(&self) {
        let (nav_open, nav_width, info_open, info_width) = {
            let session = &self.state.borrow().session;
            (
                session.nav_open,
                session.nav_width,
                session.info_open,
                session.info_width,
            )
        };
        if nav_open {
            let paned = &self.widgets.main_paned;
            let want = nav_width
                .clamp(
                    session::NAV_MIN_WIDTH + session::ACTIVITY_WIDTH,
                    session::NAV_MAX_WIDTH,
                )
                .clamp(
                    paned.min_position(),
                    paned.max_position().max(paned.min_position()),
                );
            if paned.position() != want {
                self.place_paned(paned, want);
            }
        }
        if info_open {
            let paned = &self.widgets.right_paned;
            let total = paned.width();
            if total > 200 {
                let want = (total
                    - info_width.clamp(session::INFO_MIN_WIDTH, session::INFO_MAX_WIDTH))
                .clamp(
                    paned.min_position(),
                    paned.max_position().max(paned.min_position()),
                );
                if paned.position() != want {
                    self.place_paned(paned, want);
                }
            }
        }
        // Следующий сдвиг при этой ширине — уже рукой пользователя.
        let main_total = self.widgets.main_paned.width();
        let right_total = self.widgets.right_paned.width();
        let mut state = self.state.borrow_mut();
        state.main_total = main_total;
        state.right_total = right_total;
    }

    fn place_paned(&self, paned: &gtk4::Paned, position: i32) {
        self.state.borrow_mut().dock_adjust = true;
        paned.set_position(position);
        self.state.borrow_mut().dock_adjust = false;
    }

    fn autohide_docks(&self) {
        if self.state.borrow().loading {
            return;
        }
        let (hide_nav, hide_info) = {
            let session = &self.state.borrow().session;
            (
                session.nav_open && !session.nav_pinned,
                session.info_open && !session.info_pinned,
            )
        };
        if hide_nav {
            self.state.borrow_mut().session.nav_open = false;
            self.apply_nav_dock();
        }
        if hide_info {
            self.state.borrow_mut().session.info_open = false;
            self.apply_info_dock();
        }
        if hide_nav || hide_info {
            self.save_session();
        }
    }

    fn set_status(&self, text: &str) {
        let (ui, text_pt) = {
            let session = &self.state.borrow().session;
            (session.zoom_pt, session.text_pt)
        };
        self.widgets
            .status
            .set_text(&format!("{text}    окно {ui} пт, текст {text_pt} пт"));
    }

    fn save_session(&self) {
        if self.state.borrow().loading {
            return;
        }
        if let Some(id) = self.state.borrow_mut().session_save.take() {
            id.remove();
        }
        let ctx = self.clone();
        let id = glib::timeout_add_local_once(Duration::from_millis(SESSION_SAVE_MS), move || {
            ctx.state.borrow_mut().session_save = None;
            ctx.write_session();
        });
        self.state.borrow_mut().session_save = Some(id);
    }

    fn save_session_now(&self) {
        if let Some(id) = self.state.borrow_mut().session_save.take() {
            id.remove();
        }
        self.write_session();
    }

    fn write_session(&self) {
        if self.state.borrow().loading {
            return;
        }
        let left_order = notebook_order(&self.widgets.left_notebook);
        let right_order = notebook_order(&self.widgets.right_notebook);
        let session = {
            let mut state = self.state.borrow_mut();
            self.capture_carets(&mut state);
            state.session.view_mode = state.view_mode;
            let width = self.widgets.window.width();
            let height = self.widgets.window.height();
            if width >= session::MIN_WINDOW_WIDTH && height >= session::MIN_WINDOW_HEIGHT {
                state.session.window_width = width;
                state.session.window_height = height;
            }
            // Текущая страница блокнота меняется после сигнала switch-page.
            // Раздел уже записан обработчиком, здесь его нельзя перечитывать.
            if left_order.len() as u32 == self.widgets.left_notebook.n_pages() {
                state.session.left_order = left_order;
            }
            if right_order.len() as u32 == self.widgets.right_notebook.n_pages() {
                state.session.right_order = right_order;
            }
            state.session.clone()
        };
        if let Err(error) = session.save() {
            self.set_status(&format!("Не удалось сохранить сессию: {error}"));
        }
    }
}

/// Адрес без `#фрагмента`.
fn strip_fragment(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(base, _)| base)
}

/// WebView предпросмотра без доступа к сети и без постоянного хранилища.
///
/// Чужая заметка, HTML или SVG могли тянуть картинки, стили и шрифты с
/// сервера автора (раскрывая IP и факт прочтения): фильтр по строке
/// `src="http` обходится десятком способов. Здесь весь сетевой трафик
/// WebKit уходит в прокси на закрытый порт и не доходит никуда, а
/// cookie и кэш живут только в памяти. Локальные файлы (file:) не затронуты.
fn offline_web_view() -> webkit6::WebView {
    let session = webkit6::NetworkSession::new_ephemeral();
    let nowhere = webkit6::NetworkProxySettings::new(Some("http://127.0.0.1:9"), &[]);
    session.set_proxy_settings(webkit6::NetworkProxyMode::Custom, Some(&nowhere));
    webkit6::WebView::builder()
        .network_session(&session)
        .build()
}
