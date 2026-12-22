use std::path::{Component, Path, PathBuf};

use gio::prelude::ListModelExt;
use gtk4::gio;
use gtk4::prelude::*;
use sourceview5::prelude::{BufferExt, ViewExt};
use webkit6::prelude::WebViewExt;

use text_workspace::session::ViewMode;
use text_workspace::{editor, places, session};

use super::render::CellClip;
use super::support::{anchor_line_at, buffer_text_of, scroll_top_for_line, scrolled_of};
use super::{Ctx, State};

/// Место, на которое действуют «Копировать», «Отменить» и другие команды правки.
enum EditSpot {
    /// Поле ввода или выделяемая подпись вне документа.
    Field(gtk4::Widget),
    /// Страница предпросмотра.
    Page,
    /// Активная ячейка таблицы.
    Cell,
    Document,
}

impl Ctx {
    pub(super) fn preview_focused(&self) -> bool {
        let Some(focus) = gtk4::prelude::RootExt::focus(&self.widgets.window) else {
            return false;
        };
        focus == self.widgets.preview || focus.is_ancestor(&self.widgets.preview)
    }

    pub(super) fn capture_place(&self) -> Option<places::NavPlace> {
        if self.state.borrow().browsing {
            let path = self
                .widgets
                .folder_dir
                .file()
                .and_then(|file| file.path())?;
            return Some(places::NavPlace::Folder { path });
        }
        let path = self.focused_path()?;
        let preview = self.state.borrow().view_mode == ViewMode::Preview;
        let buffer = self.focused_view().buffer();
        let offset = buffer.cursor_position();
        let line = if offset < 0 {
            0
        } else {
            buffer.iter_at_offset(offset).line().max(0) as u32
        };
        Some(places::NavPlace::File {
            path,
            line,
            preview,
        })
    }

    /// В просмотре место чтения знает только страница: курсор спрятанного
    /// редактора остался там, где был до просмотра.
    fn refine_left_place(&self, in_forward: bool) {
        if !self.preview_page_shown() {
            return;
        }
        let Some(path) = self.focused_path() else {
            return;
        };
        let ctx = self.clone();
        self.read_preview_anchor(move |line| {
            if let Some(line) = line {
                let mut state = ctx.state.borrow_mut();
                state.nav.refine_line(in_forward, &path, line);
            }
        });
    }

    pub(super) fn update_nav_buttons(&self) {
        let state = self.state.borrow();
        self.widgets.back_button.set_sensitive(state.nav.can_back());
        self.widgets
            .forward_button
            .set_sensitive(state.nav.can_forward());
    }

    pub(super) fn go(&self, path: PathBuf, line: Option<u32>) {
        let _prof = crate::ui::prof::span("go");
        if self.state.borrow().loading {
            self.open_path(path);
            if let Some(line) = line {
                self.jump_to_line(line as usize);
            }
            return;
        }
        let here = self.capture_place();
        let same_file =
            matches!(&here, Some(places::NavPlace::File { path: current, .. }) if current == &path);
        let same_spot = match &here {
            Some(places::NavPlace::File {
                path: current,
                line: at,
                ..
            }) if current == &path => line.is_none_or(|wanted| *at == wanted),
            _ => false,
        };
        if same_spot {
            // Курсор уже там, но экран могли прокрутить: щелчок по тому же
            // заголовку или найденной строке должен к ней вернуть.
            if let Some(line) = line {
                self.jump_to_line(line as usize);
                self.reveal_line_in_preview(line, true);
            }
            return;
        }
        let keep_preview = {
            let state = self.state.borrow();
            !state.browsing && state.view_mode == ViewMode::Preview
        };
        if let Some(here) = here {
            self.state.borrow_mut().nav.leave(here);
            self.refine_left_place(false);
        }
        if !same_file {
            self.state.borrow_mut().pending_jump = line;
            self.open_file(path, keep_preview);
        } else if let Some(line) = line {
            self.jump_to_line(line as usize);
            self.stash_pane_caret(self.focused_index());
            self.reveal_line_in_preview(line, true);
        }
        self.update_nav_buttons();
    }

    pub(super) fn shift_history(&self, backward: bool) {
        let here = self.capture_place();
        let dest = {
            let mut state = self.state.borrow_mut();
            // Удалённые с тех пор файлы пропускаются. Текст открытого файла
            // остаётся в окне, поэтому он ещё доступен.
            let open: Vec<PathBuf> = state.buffers.keys().cloned().collect();
            state.nav.skip_missing(backward, |path| {
                path.exists() || open.iter().any(|item| item == path)
            });
            if backward {
                state.nav.back(here)
            } else {
                state.nav.forward(here)
            }
        };
        if dest.is_some() {
            self.refine_left_place(backward);
        }
        let Some(dest) = dest else {
            self.update_nav_buttons();
            return;
        };
        match dest {
            places::NavPlace::Folder { path } => self.present_folder(path, false),
            places::NavPlace::File {
                path,
                line,
                preview,
            } => {
                let showing =
                    !self.state.borrow().browsing && self.focused_path().as_ref() == Some(&path);
                if !showing {
                    self.open_file(path.clone(), true);
                    // Файл не открылся: строка и режим не должны достаться
                    // тому, что сейчас на экране.
                    if self.focused_path().as_ref() != Some(&path) {
                        self.update_nav_buttons();
                        return;
                    }
                } else {
                    self.state.borrow_mut().browsing = false;
                }
                let mode = if preview {
                    ViewMode::Preview
                } else {
                    ViewMode::Edit
                };
                self.state.borrow_mut().view_mode = mode;
                if let Some(path) = self.focused_path() {
                    self.state.borrow_mut().session.remember_mode(path, mode);
                }
                self.jump_to_line(line as usize);
                self.stash_pane_caret(self.focused_index());
                self.reveal_line_in_preview(line, showing);
                self.apply_view_mode();
                self.update_nav_buttons();
            }
        }
    }

    pub(super) fn focused_view(&self) -> sourceview5::View {
        self.widgets.views[self.focused_index()].clone()
    }

    /// Куда направить сочетание правки. Сочетания приложения GTK обрабатывает
    /// раньше виджетов, поэтому без этой проверки Ctrl+A и буква в строке
    /// поиска заменяли весь документ.
    fn edit_spot(&self) -> EditSpot {
        let focus = gtk4::prelude::RootExt::focus(&self.widgets.window);
        // Команда из меню: фокус ещё в меню, важно место до него.
        let in_menu = |widget: &gtk4::Widget| {
            widget.is_ancestor(&self.widgets.menubar)
                || widget.ancestor(gtk4::PopoverMenu::static_type()).is_some()
        };
        let focus = match focus {
            Some(widget) if !in_menu(&widget) => Some(widget),
            _ => self.state.borrow().last_focus.upgrade(),
        };
        if let Some(focus) = focus {
            let is_view = self
                .widgets
                .views
                .iter()
                .any(|view| *view.upcast_ref::<gtk4::Widget>() == focus);
            let in_view = self
                .widgets
                .views
                .iter()
                .any(|view| focus.is_ancestor(view));
            let page = &self.widgets.preview;
            if focus == *page.upcast_ref::<gtk4::Widget>() || focus.is_ancestor(page) {
                return EditSpot::Page;
            }
            if !is_view && !in_view {
                let text = focus.is::<gtk4::Text>()
                    || focus.is::<gtk4::TextView>()
                    || focus
                        .downcast_ref::<gtk4::Label>()
                        .is_some_and(|l| l.is_selectable());
                if text {
                    return EditSpot::Field(focus);
                }
            }
        }
        if self.focused_table_cell().is_some() {
            return EditSpot::Cell;
        }
        if self.state.borrow().view_mode == ViewMode::Edit && !self.state.borrow().browsing {
            EditSpot::Document
        } else {
            EditSpot::Page
        }
    }

    pub(super) fn edit_clipboard(&self, action: CellClip) {
        if matches!(action, CellClip::Copy) && self.copy_focused_tree_path() {
            return;
        }
        match self.edit_spot() {
            EditSpot::Field(widget) => {
                let name = match action {
                    CellClip::Copy => "clipboard.copy",
                    CellClip::Cut => "clipboard.cut",
                    CellClip::Paste => "clipboard.paste",
                };
                let _ = widget.activate_action(name, None);
            }
            EditSpot::Page => {
                if matches!(action, CellClip::Copy) {
                    self.widgets.preview.execute_editing_command("Copy");
                }
            }
            EditSpot::Cell => {
                if let Some(entry) = self.active_cell_entry() {
                    self.cell_clipboard(&entry, action);
                }
            }
            EditSpot::Document => {
                let view = self.focused_view();
                match action {
                    CellClip::Copy => view.emit_copy_clipboard(),
                    CellClip::Cut => view.emit_cut_clipboard(),
                    CellClip::Paste => view.emit_paste_clipboard(),
                }
            }
        }
    }

    pub(super) fn edit_undo(&self) {
        match self.edit_spot() {
            EditSpot::Field(widget) => {
                let _ = widget.activate_action("text.undo", None);
                return;
            }
            EditSpot::Page => return,
            EditSpot::Cell => {
                self.undo_cell_text();
                return;
            }
            EditSpot::Document => {}
        }
        let buffer = self.focused_view().buffer();
        if !buffer.can_undo() {
            return;
        }
        self.suspend_cursor_paint(true);
        buffer.undo();
        self.suspend_cursor_paint(false);
        self.schedule_render();
    }

    pub(super) fn edit_redo(&self) {
        match self.edit_spot() {
            EditSpot::Field(widget) => {
                let _ = widget.activate_action("text.redo", None);
                return;
            }
            EditSpot::Page => return,
            EditSpot::Cell => {
                self.redo_cell_text();
                return;
            }
            EditSpot::Document => {}
        }
        let buffer = self.focused_view().buffer();
        if !buffer.can_redo() {
            return;
        }
        self.suspend_cursor_paint(true);
        buffer.redo();
        self.suspend_cursor_paint(false);
        self.schedule_render();
    }

    pub(super) fn edit_select_all(&self) {
        match self.edit_spot() {
            EditSpot::Field(widget) => {
                let _ = widget.activate_action("selection.select-all", None);
                return;
            }
            EditSpot::Page => {
                self.widgets.preview.execute_editing_command("SelectAll");
                return;
            }
            EditSpot::Cell => {
                self.select_cell_text();
                return;
            }
            EditSpot::Document => {}
        }
        let buffer = self.focused_view().buffer();
        let start = buffer.start_iter();
        let end = buffer.end_iter();
        buffer.select_range(&start, &end);
        self.focused_view().grab_focus();
    }

    pub(super) fn jump_to_line(&self, line: usize) {
        self.place_cursor(self.focused_index(), line as u32, 0, true);
    }

    pub(super) fn editor_anchor_line(&self) -> Option<u32> {
        let view = self.focused_view();
        let buffer = view.buffer();
        let cursor = {
            let offset = buffer.cursor_position();
            let iter = if offset < 0 {
                buffer.start_iter()
            } else {
                buffer.iter_at_offset(offset)
            };
            iter.line().max(0) as u32
        };
        let Some(scroll) = scrolled_of(&view) else {
            return Some(cursor);
        };
        let adj = scroll.vadjustment();
        if adj.page_size() < 1.0 {
            return Some(cursor);
        }
        let y = (adj.value() + adj.page_size() / 3.0).round() as i32;
        let (iter, _) = gtk4::prelude::TextViewExt::line_at_y(&view, y);
        let line = iter.line().max(0);
        if line == 0 && adj.value() > adj.page_size() {
            let upper = adj.upper().max(1.0);
            let ratio = (adj.value() / upper).clamp(0.0, 1.0);
            let estimate = ((buffer.line_count().max(1) as f64) * ratio).floor() as u32;
            return Some(estimate.max(1));
        }
        let next_top = buffer
            .iter_at_line(line + 1)
            .map(|next| gtk4::prelude::TextViewExt::line_yrange(&view, &next).0);
        Some(anchor_line_at(y, line, next_top).max(0) as u32)
    }

    pub(super) fn scroll_editor_to_line(&self, line: u32) -> bool {
        let view = self.focused_view();
        let Some(scroll) = scrolled_of(&view) else {
            return false;
        };
        let adj = scroll.vadjustment();
        if adj.page_size() < 1.0 {
            return false;
        }
        let Some(iter) = view.buffer().iter_at_line(line as i32) else {
            return true;
        };
        let (top, _) = gtk4::prelude::TextViewExt::line_yrange(&view, &iter);
        if line > 0 && top == 0 {
            return false;
        }
        adj.set_value(scroll_top_for_line(
            top as f64,
            adj.page_size(),
            adj.upper(),
        ));
        true
    }

    pub(super) fn set_theme(&self, theme: &str) {
        if self.state.borrow().session.theme == theme {
            return;
        }
        self.state.borrow_mut().session.theme = theme.to_string();
        let buffers: Vec<sourceview5::Buffer> = self
            .state
            .borrow()
            .buffers
            .values()
            .map(|entry| entry.buffer.clone())
            .collect();
        for buffer in buffers {
            self.apply_scheme(&buffer);
        }
        self.apply_scheme(&self.widgets.empty_buffer);
        self.save_session();
    }

    pub(super) fn apply_scheme(&self, buffer: &sourceview5::Buffer) {
        let theme = self.state.borrow().session.theme.clone();
        let scheme = sourceview5::StyleSchemeManager::default().scheme(&theme);
        buffer.set_style_scheme(scheme.as_ref());
    }

    pub(super) fn apply_language(&self, buffer: &sourceview5::Buffer, path: &Path) {
        let language = sourceview5::LanguageManager::default().guess_language(Some(path), None);
        buffer.set_language(language.as_ref());
    }

    pub(super) fn apply_profile(&self, view: &sourceview5::View) {
        let language_id = view
            .buffer()
            .downcast::<sourceview5::Buffer>()
            .ok()
            .and_then(|buffer| buffer.language())
            .map(|language| language.id().to_string());
        let profile = editor::profile_for(language_id.as_deref());
        self.ensure_line_gutter(view);
        view.set_highlight_current_line(true);
        view.set_tab_width(profile.tab_width);
        view.set_insert_spaces_instead_of_tabs(profile.insert_spaces);
        view.set_wrap_mode(self.wrap_mode());
    }

    pub(super) fn wrap_mode(&self) -> gtk4::WrapMode {
        if self.state.borrow().session.word_wrap {
            gtk4::WrapMode::WordChar
        } else {
            gtk4::WrapMode::None
        }
    }

    pub(super) fn apply_wrap(&self) {
        let mode = self.wrap_mode();
        for view in &self.widgets.views {
            view.set_wrap_mode(mode);
        }
    }

    pub(super) fn stash_pane_caret(&self, pane: usize) {
        if self.state.borrow().loading {
            return;
        }
        let Some(path) = self
            .state
            .borrow()
            .session
            .pane_paths
            .get(pane)
            .cloned()
            .flatten()
        else {
            return;
        };
        if !self.view_shows_path(pane, &path) {
            return;
        }
        let buffer = self.widgets.views[pane].buffer();
        let offset = buffer.cursor_position();
        let iter = if offset < 0 {
            buffer.start_iter()
        } else {
            buffer.iter_at_offset(offset)
        };
        let place = session::CaretPlace {
            path,
            line: iter.line().max(0) as u32,
            column: iter.line_offset().max(0) as u32,
        };
        session::remember_caret(&mut self.state.borrow_mut().session.carets, place);
    }

    fn view_shows_path(&self, pane: usize, path: &Path) -> bool {
        let Some(entry) = self
            .state
            .borrow()
            .buffers
            .get(path)
            .map(|entry| entry.buffer.clone())
        else {
            return false;
        };
        self.widgets.views[pane]
            .buffer()
            .downcast::<sourceview5::Buffer>()
            .ok()
            .is_some_and(|buffer| buffer == entry)
    }

    pub(super) fn reveal_pane_caret(&self, pane: usize, path: &Path) {
        let saved = self
            .state
            .borrow()
            .session
            .carets
            .iter()
            .find(|place| place.path == path)
            .map(|place| (place.line, place.column));
        if let Some((line, column)) = saved {
            self.place_cursor(pane, line, column, true);
            return;
        }
        let view = &self.widgets.views[pane];
        let buffer = view.buffer();
        let offset = buffer.cursor_position();
        let iter = if offset < 0 {
            buffer.start_iter()
        } else {
            buffer.iter_at_offset(offset)
        };
        self.place_cursor(
            pane,
            iter.line().max(0) as u32,
            iter.line_offset().max(0) as u32,
            true,
        );
    }

    pub(super) fn settle_open_place(&self, pane: usize, path: &Path, clear_jump: bool) {
        let _prof = crate::ui::prof::span("settle_open_place");
        if self.state.borrow().loading {
            return;
        }
        let jump = if clear_jump {
            self.state.borrow_mut().pending_jump.take()
        } else {
            self.state.borrow().pending_jump
        };
        if let Some(line) = jump {
            self.jump_to_line(line as usize);
            self.stash_pane_caret(pane);
            // Страница нового файла ещё грузится: прокрутить после загрузки.
            self.reveal_line_in_preview(line, false);
            return;
        }
        self.reveal_pane_caret(pane, path);
    }

    pub(super) fn capture_carets(&self, state: &mut State) {
        for pane in 0..2 {
            let Some(path) = state.session.pane_paths.get(pane).cloned().flatten() else {
                continue;
            };
            let Some(entry) = state.buffers.get(&path).map(|entry| entry.buffer.clone()) else {
                continue;
            };
            let buffer = self.widgets.views[pane].buffer();
            let same = buffer
                .clone()
                .downcast::<sourceview5::Buffer>()
                .ok()
                .is_some_and(|showing| showing == entry);
            if !same {
                continue;
            }
            let offset = buffer.cursor_position();
            let iter = if offset < 0 {
                buffer.start_iter()
            } else {
                buffer.iter_at_offset(offset)
            };
            session::remember_caret(
                &mut state.session.carets,
                session::CaretPlace {
                    path,
                    line: iter.line().max(0) as u32,
                    column: iter.line_offset().max(0) as u32,
                },
            );
        }
    }

    pub(super) fn restore_carets(&self, session: &session::Session) {
        let focused = session.focused_pane.min(1);
        for (pane, path) in session.pane_paths.iter().enumerate() {
            let Some(path) = path else {
                continue;
            };
            let Some(place) = session.carets.iter().find(|place| &place.path == path) else {
                continue;
            };
            self.place_cursor(pane, place.line, place.column, pane == focused);
        }
    }

    pub(super) fn place_cursor(&self, pane: usize, line: u32, column: u32, focus: bool) {
        let Some(view) = self.widgets.views.get(pane) else {
            return;
        };
        let buffer = view.buffer();
        let last = (buffer.line_count() - 1).max(0);
        let line = (line as i32).clamp(0, last);
        let Some(mut iter) = buffer.iter_at_line(line) else {
            return;
        };
        let mut line_end = iter;
        if !line_end.ends_line() {
            line_end.forward_to_line_end();
        }
        let max_col = line_end.line_offset().max(0) as u32;
        let col = column.min(max_col);
        if col > 0 {
            iter.forward_chars(col as i32);
        }
        buffer.place_cursor(&iter);
        if focus {
            view.grab_focus();
        }
        // Прокрутка в том же такте, что и set_buffer, роняет GTK: кэш строк
        // ещё от старого буфера. Ждём показ поля и следующий такт.
        scroll_view_later(view, line, col);
    }

    pub(super) fn focused_index(&self) -> usize {
        let state = self.state.borrow();
        if state.session.split {
            state.session.focused_pane.min(1)
        } else {
            0
        }
    }

    pub(super) fn focused_path(&self) -> Option<PathBuf> {
        let pane = self.focused_index();
        self.state
            .borrow()
            .session
            .pane_paths
            .get(pane)
            .cloned()
            .flatten()
    }

    pub(super) fn buffer_text(&self, path: &Path) -> Option<String> {
        self.state
            .borrow()
            .buffers
            .get(path)
            .map(|entry| buffer_text_of(&entry.buffer))
    }

    pub(super) fn pin_path(&self) -> Option<PathBuf> {
        let state = self.state.borrow();
        state
            .session
            .active_pin_path()
            .map(|path| path.to_path_buf())
    }

    pub(super) fn browse_focused(&self) {
        if let Some(path) = self.focused_path() {
            self.show_folder(path);
            return;
        }
        if let Some(pin) = self.pin_path() {
            self.show_folder(pin);
            return;
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        self.show_folder(home);
    }

    pub(super) fn show_folder(&self, path: PathBuf) {
        self.present_folder(path, true);
    }

    pub(super) fn present_folder(&self, path: PathBuf, record: bool) {
        let dir = if path.is_dir() {
            path
        } else {
            let Some(parent) = path.parent() else {
                self.set_status("Это не каталог");
                return;
            };
            if parent.as_os_str().is_empty() {
                self.set_status("Это не каталог");
                return;
            }
            parent.to_path_buf()
        };
        if !dir.is_dir() {
            self.set_status("Каталог недоступен");
            return;
        }
        if record && !self.state.borrow().loading {
            let here = self.capture_place();
            let same = matches!(&here, Some(places::NavPlace::Folder { path }) if path == &dir);
            if !same {
                if let Some(here) = here {
                    self.state.borrow_mut().nav.leave(here);
                }
            }
        }
        self.widgets
            .folder_dir
            .set_file(Some(&gio::File::for_path(&dir)));
        self.fill_crumbs(&dir);
        let can_up = dir
            .parent()
            .is_some_and(|parent| !parent.as_os_str().is_empty() && parent != dir);
        self.widgets.folder_up.set_sensitive(can_up);
        self.state.borrow_mut().browsing = true;
        self.apply_view_mode();
        self.widgets.folder_view.grab_focus();
        self.update_nav_buttons();
    }

    pub(super) fn folder_up(&self) {
        let Some(dir) = self.widgets.folder_dir.file().and_then(|file| file.path()) else {
            return;
        };
        let Some(parent) = dir.parent() else {
            return;
        };
        if parent.as_os_str().is_empty() || parent == dir {
            return;
        }
        self.show_folder(parent.to_path_buf());
    }

    pub(super) fn open_folder_item(&self, position: u32) {
        let Some(info) = self
            .widgets
            .folder_view
            .model()
            .and_then(|model| model.item(position))
            .and_then(|item| item.downcast::<gio::FileInfo>().ok())
        else {
            return;
        };
        let Some(path) = info
            .attribute_object("standard::file")
            .and_then(|file| file.downcast::<gio::File>().ok())
            .and_then(|file| file.path())
        else {
            return;
        };
        if path.is_dir() {
            self.show_folder(path);
            return;
        }
        self.go(path, None);
    }

    pub(super) fn fill_crumbs(&self, dir: &Path) {
        let crumbs = &self.widgets.folder_crumbs;
        while let Some(child) = crumbs.first_child() {
            crumbs.remove(&child);
        }
        let mut acc = PathBuf::new();
        let mut first = true;
        for component in dir.components() {
            let label = match component {
                Component::RootDir => "Корень".to_string(),
                Component::Normal(name) => name.to_string_lossy().into_owned(),
                _ => continue,
            };
            acc.push(component);
            if !first {
                let sep = gtk4::Label::new(Some("›"));
                sep.add_css_class("dim-label");
                sep.set_margin_start(2);
                sep.set_margin_end(2);
                crumbs.append(&sep);
            }
            first = false;
            let button = gtk4::Button::with_label(&label);
            button.add_css_class("flat");
            button.add_css_class("crumb");
            let target = acc.clone();
            let ctx = self.clone();
            button.connect_clicked(move |_| ctx.show_folder(target.clone()));
            crumbs.append(&button);
        }
    }
}

fn scroll_view_later(view: &sourceview5::View, line: i32, column: u32) {
    let queue = move |view: sourceview5::View| {
        gtk4::glib::idle_add_local_once(move || {
            if !view.is_realized() {
                return;
            }
            let buffer = view.buffer();
            let last = (buffer.line_count() - 1).max(0);
            let line = line.clamp(0, last);
            let Some(mut iter) = buffer.iter_at_line(line) else {
                return;
            };
            let mut line_end = iter;
            if !line_end.ends_line() {
                line_end.forward_to_line_end();
            }
            let max_col = line_end.line_offset().max(0) as u32;
            let col = column.min(max_col);
            if col > 0 {
                iter.forward_chars(col as i32);
            }
            view.scroll_to_iter(&mut iter, 0.25, false, 0.0, 0.0);
        });
    };
    if view.is_realized() {
        queue(view.clone());
        return;
    }
    // Обработчик одноразовый: раньше каждый вызов для ещё не показанного
    // поля добавлял новый и навсегда, и при каждом следующем показе поле
    // прокручивалось столько раз, сколько их накопилось.
    let handler: std::rc::Rc<std::cell::Cell<Option<gtk4::glib::SignalHandlerId>>> =
        Default::default();
    let once = handler.clone();
    let id = view.connect_realize(move |view| {
        if let Some(id) = once.take() {
            view.disconnect(id);
        }
        queue(view.clone());
    });
    handler.set(Some(id));
}
