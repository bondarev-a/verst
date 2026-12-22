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

/// Предел для уменьшенных копий (в сжатом виде) и для миниатюр редактора.
const LIGHT_CACHE_BYTES: usize = 48 * 1024 * 1024;
const THUMB_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// Миниатюра в редакторе не выше этого, чтобы текст рядом был виден.
const THUMB_HEIGHT: u32 = 320;

/// Сжатая уменьшенная копия и её тип.
type Copy = (glib::Bytes, &'static str);
type Light = (PathBuf, SystemTime, Copy);

static LIGHT: Mutex<Vec<Light>> = Mutex::new(Vec::new());

/// Держится на время разжатия очень большой картинки: две схемы по 400 МБ
/// сразу не нужны. Обычные фотографии разжимаются одновременно.
static HUGE: Mutex<()> = Mutex::new(());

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

fn cached_light(path: &Path, time: SystemTime) -> Option<Copy> {
    let mut cache = LIGHT.lock().unwrap_or_else(|broken| broken.into_inner());
    let at = cache.iter().position(|(p, t, _)| p == path && *t == time)?;
    let entry = cache.remove(at);
    let copy = entry.2.clone();
    cache.push(entry);
    Some(copy)
}

/// Разжать в рамку. EXIF-поворот учитывается до уменьшения, иначе снимок,
/// снятый боком, выходил мельче рамки.
fn decode_at(path: &Path, size: Option<(u32, u32)>, width: i32, height: i32) -> Option<Pixbuf> {
    let turned = size.is_some_and(|(w, h)| {
        Pixbuf::file_info(path)
            .is_some_and(|(_, raw_w, raw_h)| w != h && (raw_w as u32, raw_h as u32) == (h, w))
    });
    let (width, height) = if turned {
        (height, width)
    } else {
        (width, height)
    };
    let pixbuf = Pixbuf::from_file_at_scale(path, width, height, true).ok()?;
    Some(pixbuf.apply_embedded_orientation().unwrap_or(pixbuf))
}

/// Уменьшенная копия тяжёлой картинки. Работает долго, вызывать в фоне.
/// Без прозрачности — JPEG: он сжимается вчетверо быстрее PNG и меньше.
fn light_copy(path: &Path) -> Option<Copy> {
    let time = modified(path)?;
    if let Some(copy) = cached_light(path, time) {
        return Some(copy);
    }
    let size = pictures::size(path)?;
    if !pictures::is_heavy(size) || pictures::is_too_big(size) {
        return None;
    }
    let _alone =
        pictures::is_huge(size).then(|| HUGE.lock().unwrap_or_else(|broken| broken.into_inner()));
    // Пока ждали очереди, копию мог сделать другой поток.
    if let Some(copy) = cached_light(path, time) {
        return Some(copy);
    }
    let pixbuf = decode_at(path, Some(size), LIGHT_WIDTH.min(size.0) as i32, -1)?;
    let png = |pixbuf: &Pixbuf| {
        pixbuf
            .save_to_bufferv("png", &[("compression", "2")])
            .map(|bytes| (glib::Bytes::from_owned(bytes), "image/png"))
    };
    let copy = if pixbuf.has_alpha() {
        png(&pixbuf)
    } else {
        pixbuf
            .save_to_bufferv("jpeg", &[("quality", "88")])
            .map(|bytes| (glib::Bytes::from_owned(bytes), "image/jpeg"))
            .or_else(|_| png(&pixbuf))
    }
    .ok()?;
    let mut cache = LIGHT.lock().unwrap_or_else(|broken| broken.into_inner());
    cache.retain(|(p, _, _)| p != path);
    cache.push((path.to_path_buf(), time, copy.clone()));
    trim(&mut cache, LIGHT_CACHE_BYTES, |(_, _, (b, _))| b.len());
    Some(copy)
}

/// Миниатюра. `known` — размер из заголовка; у WebP и SVG он неизвестен, и
/// рамка считается здесь по их собственному размеру.
fn decode_thumb(
    path: &Path,
    known: Option<(u32, u32)>,
    wanted: (u32, u32),
    limit: (u32, u32),
) -> Option<Pixels> {
    if known.is_some_and(pictures::is_too_big) {
        return None;
    }
    let (width, height) = match known {
        Some(_) => wanted,
        None => {
            let (_, w, h) = Pixbuf::file_info(path)?;
            let own = (w.max(1) as u32, h.max(1) as u32);
            if pictures::is_too_big(own) {
                return None;
            }
            pictures::fit(own, limit.0, limit.1)
        }
    };
    let (width, height) = (width as i32, height as i32);
    // JPEG уменьшается уже при разжатии, поэтому копия нужна только очень
    // большим картинкам: она пригодится и странице просмотра.
    let pixbuf = if known.is_some_and(pictures::is_huge) {
        let stream = gio::MemoryInputStream::from_bytes(&light_copy(path)?.0);
        Pixbuf::from_stream_at_scale(&stream, width, height, true, gio::Cancellable::NONE).ok()?
    } else {
        decode_at(path, known, width, height)?
    };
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
    fill_thumb(&host, path, max_width, scale);
    host.upcast()
}

/// Показать картинку в `host` под новую ширину. Прежняя остаётся на экране,
/// пока не готова новая.
pub(super) fn fill_thumb(host: &gtk4::Box, path: Option<&Path>, max_width: u32, scale: u32) {
    let old = host
        .first_child()
        .and_then(|child| child.downcast::<gtk4::Picture>().ok());
    let Some((path, time)) = path
        .filter(|path| path.is_file())
        .and_then(|path| Some((path.to_path_buf(), modified(path)?)))
    else {
        if host.first_child().is_none() {
            host.append(&missing_label());
        }
        return;
    };
    let known = pictures::size(&path);
    // Размер WebP и SVG станет известен после разжатия: пока место с запасом.
    let shown = match known {
        Some(size) => pictures::fit(size, max_width, THUMB_HEIGHT),
        None => (max_width, THUMB_HEIGHT),
    };
    let scale = scale.max(1);
    let wanted = (shown.0 * scale, shown.1 * scale);
    if let Some(old) = &old {
        if known.is_some() && (old.width_request(), old.height_request()) == size_of(shown) {
            return;
        }
    }
    let picture = old.unwrap_or_else(|| {
        let picture = gtk4::Picture::new();
        picture.set_can_shrink(true);
        picture.set_content_fit(gtk4::ContentFit::Contain);
        host.append(&picture);
        picture
    });
    let place = move |picture: &gtk4::Picture, texture: &gdk::Texture| {
        let shown = match known {
            Some(_) => shown,
            None => (
                (texture.width() as u32 / scale).max(1),
                (texture.height() as u32 / scale).max(1),
            ),
        };
        let (width, height) = size_of(shown);
        picture.set_size_request(width, height);
        picture.set_paintable(Some(texture));
    };
    if let Some(texture) = cached_thumb(&path, time, wanted) {
        place(&picture, &texture);
        return;
    }
    if known.is_some() {
        let (width, height) = size_of(shown);
        picture.set_size_request(width, height);
    }
    // Последний запрос для этого виджета: ширина могла смениться ещё раз.
    let mark = next_mark();
    picture.set_widget_name(&mark);
    let weak = picture.downgrade();
    let host = host.downgrade();
    glib::spawn_future_local(async move {
        let file = path.clone();
        let limit = (max_width * scale, THUMB_HEIGHT * scale);
        let pixels = gio::spawn_blocking(move || decode_thumb(&file, known, wanted, limit))
            .await
            .ok()
            .flatten();
        let texture = pixels.as_ref().map(texture_of);
        if let Some(texture) = &texture {
            keep_thumb(&path, time, wanted, texture);
        }
        let (Some(picture), Some(host)) = (weak.upgrade(), host.upgrade()) else {
            return;
        };
        if picture.widget_name() != mark {
            return;
        }
        match texture {
            Some(texture) => place(&picture, &texture),
            None => {
                host.remove(&picture);
                host.append(&missing_label());
            }
        }
    });
}

fn size_of((width, height): (u32, u32)) -> (i32, i32) {
    (width as i32, height as i32)
}

/// Новая метка запроса: ответ с устаревшей меткой не показывается.
fn next_mark() -> String {
    thread_local! {
        static COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    COUNT.with(|count| {
        count.set(count.get() + 1);
        format!("image-{}", count.get())
    })
}

fn missing_label() -> gtk4::Label {
    let label = gtk4::Label::new(Some("[изображение]"));
    label.add_css_class("dim-label");
    label
}

/// Открытый файл-картинка. Тяжёлая показывается уменьшенной: в окно она всё
/// равно вписана целиком.
pub(super) fn show_file(picture: &gtk4::Picture, path: &Path) {
    // Метка есть у каждого показа, и у лёгкой картинки тоже: иначе огромная,
    // которую открыли раньше, появлялась поверх неё.
    let mark = next_mark();
    picture.set_widget_name(&mark);
    let size = pictures::size(path);
    if !size.is_some_and(pictures::is_heavy) {
        picture.set_file(Some(&gio::File::for_path(path)));
        return;
    }
    picture.set_file(None::<&gio::File>);
    let picture = picture.clone();
    let path = path.to_path_buf();
    glib::spawn_future_local(async move {
        let file = path.clone();
        let copy = gio::spawn_blocking(move || light_copy(&file))
            .await
            .ok()
            .flatten();
        if picture.widget_name() != mark {
            return;
        }
        match copy.and_then(|(bytes, _)| gdk::Texture::from_bytes(&bytes).ok()) {
            Some(texture) => picture.set_paintable(Some(&texture)),
            // Слишком большую не показываем совсем: она заняла бы всю память.
            None if size.is_some_and(pictures::is_too_big) => {}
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
/// которые удалось разжать, и только пересжатыми.
pub(super) fn serve_light(request: &webkit6::URISchemeRequest) {
    let request = request.clone();
    let path = request
        .path()
        .and_then(|path| pictures::decode_path(&path))
        .map(PathBuf::from);
    glib::spawn_future_local(async move {
        let copy = match path {
            Some(path) => gio::spawn_blocking(move || light_copy(&path))
                .await
                .ok()
                .flatten(),
            None => None,
        };
        match copy {
            Some((bytes, kind)) => {
                let stream = gio::MemoryInputStream::from_bytes(&bytes);
                request.finish(&stream, bytes.len() as i64, Some(kind));
            }
            None => request.finish_error(&mut glib::Error::new(
                gio::IOErrorEnum::NotFound,
                "нет картинки",
            )),
        }
    });
}
