//! Разжатие картинок в фоне: уменьшенные копии для предпросмотра и миниатюры
//! для редактора. Главный поток картинки не разжимает.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use text_workspace::pictures::{self, LIGHT_WIDTH};

/// Предел для уменьшенных копий (сжатые PNG) и для миниатюр редактора.
const LIGHT_CACHE_BYTES: usize = 48 * 1024 * 1024;
const THUMB_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// Миниатюра в редакторе не выше этого, чтобы текст рядом был виден.
const THUMB_HEIGHT: u32 = 320;

type Light = (PathBuf, SystemTime, glib::Bytes);

/// Замок держится на всё время разжатия: две схемы по 400 МБ сразу не нужны.
static LIGHT: Mutex<Vec<Light>> = Mutex::new(Vec::new());

type Thumb = (PathBuf, SystemTime, (u32, u32), gdk::Texture);

thread_local! {
    static THUMBS: RefCell<Vec<Thumb>> = const { RefCell::new(Vec::new()) };
}

struct Pixels {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    stride: usize,
    alpha: bool,
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Убрать самые давние записи, пока кэш не уложится. Последняя остаётся.
fn trim<T>(cache: &mut Vec<T>, limit: usize, bytes: impl Fn(&T) -> usize) {
    while cache.len() > 1 && cache.iter().map(&bytes).sum::<usize>() > limit {
        cache.remove(0);
    }
}

/// Уменьшенная копия тяжёлой картинки в PNG. Работает долго, вызывать в фоне.
fn light_png(path: &Path) -> Option<glib::Bytes> {
    let time = modified(path)?;
    let mut cache = LIGHT.lock().unwrap_or_else(|broken| broken.into_inner());
    if let Some(at) = cache.iter().position(|(p, t, _)| p == path && *t == time) {
        let entry = cache.remove(at);
        let bytes = entry.2.clone();
        cache.push(entry);
        return Some(bytes);
    }
    let pixbuf = Pixbuf::from_file_at_scale(path, LIGHT_WIDTH as i32, -1, true).ok()?;
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let bytes = glib::Bytes::from_owned(pixbuf.save_to_bufferv("png", &[]).ok()?);
    cache.retain(|(p, _, _)| p != path);
    cache.push((path.to_path_buf(), time, bytes.clone()));
    trim(&mut cache, LIGHT_CACHE_BYTES, |(_, _, b)| b.len());
    Some(bytes)
}

fn decode_thumb(path: &Path, heavy: bool, (width, height): (u32, u32)) -> Option<Pixels> {
    let (width, height) = (width as i32, height as i32);
    let pixbuf = if heavy {
        let stream = gio::MemoryInputStream::from_bytes(&light_png(path)?);
        Pixbuf::from_stream_at_scale(&stream, width, height, true, gio::Cancellable::NONE)
    } else {
        Pixbuf::from_file_at_scale(path, width, height, true)
    }
    .ok()?;
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    Some(Pixels {
        bytes: pixbuf.read_pixel_bytes(),
        width: pixbuf.width(),
        height: pixbuf.height(),
        stride: pixbuf.rowstride() as usize,
        alpha: pixbuf.has_alpha(),
    })
}

fn texture_of(pixels: &Pixels) -> gdk::Texture {
    let format = if pixels.alpha {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    gdk::MemoryTexture::new(
        pixels.width,
        pixels.height,
        format,
        &pixels.bytes,
        pixels.stride,
    )
    .upcast()
}

fn cached_thumb(path: &Path, time: SystemTime, size: (u32, u32)) -> Option<gdk::Texture> {
    THUMBS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let at = cache
            .iter()
            .position(|(p, t, s, _)| p == path && *t == time && *s == size)?;
        let entry = cache.remove(at);
        let texture = entry.3.clone();
        cache.push(entry);
        Some(texture)
    })
}

fn keep_thumb(path: &Path, time: SystemTime, size: (u32, u32), texture: &gdk::Texture) {
    THUMBS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|(p, t, s, _)| p != path || (*t == time && *s != size));
        cache.push((path.to_path_buf(), time, size, texture.clone()));
        trim(&mut cache, THUMB_CACHE_BYTES, |(_, _, _, t)| {
            t.width() as usize * t.height() as usize * 4
        });
    });
}

/// Картинка в тексте редактора. Место под неё занимается сразу по размеру из
/// заголовка файла, сама картинка появляется, когда разожмётся.
pub(super) fn thumb_widget(path: Option<&Path>, max_width: u32, scale: u32) -> gtk4::Widget {
    let host = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    let Some((path, time)) = path
        .filter(|path| path.is_file())
        .and_then(|path| Some((path.to_path_buf(), modified(path)?)))
    else {
        host.append(&missing_label());
        return host.upcast();
    };
    let known = pictures::size(&path);
    // Размер неизвестен (SVG, WebP): рамка целиком, размер станет известен потом.
    let shown = pictures::fit(
        known.unwrap_or((max_width, THUMB_HEIGHT)),
        max_width,
        THUMB_HEIGHT,
    );
    let wanted = (shown.0 * scale.max(1), shown.1 * scale.max(1));
    let picture = gtk4::Picture::new();
    picture.set_can_shrink(true);
    picture.set_content_fit(gtk4::ContentFit::Contain);
    picture.set_size_request(shown.0 as i32, shown.1 as i32);
    host.append(&picture);
    if let Some(texture) = cached_thumb(&path, time, wanted) {
        picture.set_paintable(Some(&texture));
        return host.upcast();
    }
    let heavy = known.is_some_and(pictures::is_heavy);
    let weak = host.downgrade();
    glib::spawn_future_local(async move {
        let file = path.clone();
        let pixels = gio::spawn_blocking(move || decode_thumb(&file, heavy, wanted))
            .await
            .ok()
            .flatten();
        let texture = pixels.as_ref().map(texture_of);
        if let Some(texture) = &texture {
            keep_thumb(&path, time, wanted, texture);
        }
        let Some(host) = weak.upgrade() else {
            return;
        };
        match texture {
            Some(texture) => picture.set_paintable(Some(&texture)),
            None => {
                host.remove(&picture);
                host.append(&missing_label());
            }
        }
    });
    host.upcast()
}

fn missing_label() -> gtk4::Label {
    let label = gtk4::Label::new(Some("[изображение]"));
    label.add_css_class("dim-label");
    label
}

/// Открытый файл-картинка. Тяжёлая показывается уменьшенной: в окно она всё
/// равно вписана целиком.
pub(super) fn show_file(picture: &gtk4::Picture, path: &Path) {
    if !pictures::size(path).is_some_and(pictures::is_heavy) {
        picture.set_file(Some(&gio::File::for_path(path)));
        return;
    }
    // Имя виджета помечает, какой файл ждём: за это время могли открыть другой.
    picture.set_file(None::<&gio::File>);
    let mark = path.to_string_lossy().to_string();
    picture.set_widget_name(&mark);
    let picture = picture.clone();
    let path = path.to_path_buf();
    glib::spawn_future_local(async move {
        let file = path.clone();
        let bytes = gio::spawn_blocking(move || light_png(&file))
            .await
            .ok()
            .flatten();
        if picture.widget_name() != mark {
            return;
        }
        match bytes.and_then(|bytes| gdk::Texture::from_bytes(&bytes).ok()) {
            Some(texture) => picture.set_paintable(Some(&texture)),
            None => picture.set_file(Some(&gio::File::for_path(&path))),
        }
    });
}

/// Забыть ожидаемую картинку: показывается другой файл.
pub(super) fn clear_file(picture: &gtk4::Picture) {
    picture.set_widget_name("");
    picture.set_file(None::<&gio::File>);
}

/// Ответ странице на запрос уменьшенной копии. Отдаются только картинки,
/// которые удалось разжать, и только в виде PNG.
pub(super) fn serve_light(request: &webkit6::URISchemeRequest) {
    let request = request.clone();
    let path = request
        .path()
        .and_then(|path| pictures::decode_path(&path))
        .map(PathBuf::from);
    glib::spawn_future_local(async move {
        let bytes = match path {
            Some(path) => gio::spawn_blocking(move || {
                pictures::size(&path)?;
                light_png(&path)
            })
            .await
            .ok()
            .flatten(),
            None => None,
        };
        match bytes {
            Some(bytes) => {
                let stream = gio::MemoryInputStream::from_bytes(&bytes);
                request.finish(&stream, bytes.len() as i64, Some("image/png"));
            }
            None => request.finish_error(&mut glib::Error::new(
                gio::IOErrorEnum::NotFound,
                "нет картинки",
            )),
        }
    });
}
