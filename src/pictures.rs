//! Картинки заметок: размер по заголовку файла и подмена тяжёлых картинок.
//!
//! Схема 36960×3132 занимает в PNG меньше мегабайта, а в памяти — 460 МБ.
//! WebKit не держит такие картинки разжатыми и разжимал их заново при
//! прокрутке: до 1,3 с на кадр. На экране от неё видно не больше ширины окна,
//! поэтому показывается уменьшенная копия.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Ширина уменьшенной копии: с запасом на экран с масштабом 200 %.
pub const LIGHT_WIDTH: u32 = 2400;

/// Больше этого не разжимаем вовсе: PNG в несколько сотен килобайт может
/// развернуться в десятки гигабайт и уронить систему.
pub const MAX_PIXELS: u64 = 300_000_000;

/// Меньше этого числа точек картинка разжимается быстро.
const HEAVY_PIXELS: u64 = 4_000_000;

/// Около 200 МБ в памяти.
const HUGE_PIXELS: u64 = 50_000_000;

/// Схема адресов, по которой страница получает уменьшенную копию.
pub const LIGHT_SCHEME: &str = "verst-img";

/// Картинку пора показывать уменьшенной. Высокая и узкая (снимок длинной
/// страницы) не подходит: её ширина и так помещается на экран.
pub fn is_heavy(size: (u32, u32)) -> bool {
    let count = pixels(size);
    (size.0 > LIGHT_WIDTH && count > HEAVY_PIXELS) || count > HUGE_PIXELS
}

/// Очень большая картинка: такие разжимаются по одной.
pub fn is_huge(size: (u32, u32)) -> bool {
    pixels(size) > HUGE_PIXELS
}

pub fn is_too_big(size: (u32, u32)) -> bool {
    pixels(size) > MAX_PIXELS
}

fn pixels((width, height): (u32, u32)) -> u64 {
    u64::from(width) * u64::from(height)
}

/// Размер, вписанный в рамку, без увеличения.
pub fn fit((width, height): (u32, u32), max_width: u32, max_height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (f64::from(max_width) / w)
        .min(f64::from(max_height) / h)
        .min(1.0);
    (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

/// Размер PNG, JPEG или GIF в том виде, как его показывают (с поворотом из
/// EXIF). Читается только заголовок. None — другой формат или битый файл.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    // Именованный канал вместо файла подвесил бы открытие.
    if !path.is_file() {
        return None;
    }
    let mut file = BufReader::new(File::open(path).ok()?);
    size_of(&mut file).filter(|(w, h)| *w > 0 && *h > 0)
}

fn size_of(file: &mut (impl Read + Seek)) -> Option<(u32, u32)> {
    let mut head = [0u8; 24];
    file.read_exact(&mut head).ok()?;
    if head.starts_with(b"\x89PNG\r\n\x1a\n") && &head[12..16] == b"IHDR" {
        let at = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
        return Some((at(16), at(20)));
    }
    if head.starts_with(b"GIF8") {
        let at = |i: usize| u32::from(u16::from_le_bytes([head[i], head[i + 1]]));
        return Some((at(6), at(8)));
    }
    if head.starts_with(b"\xff\xd8") {
        file.seek(SeekFrom::Start(2)).ok()?;
        return jpeg_size(file);
    }
    None
}

fn jpeg_size(file: &mut (impl Read + Seek)) -> Option<(u32, u32)> {
    let mut turned = false;
    loop {
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).ok()?;
        if byte[0] != 0xff {
            return None;
        }
        while byte[0] == 0xff {
            file.read_exact(&mut byte).ok()?;
        }
        let marker = byte[0];
        let mut len = [0u8; 2];
        file.read_exact(&mut len).ok()?;
        let len = u16::from_be_bytes(len).checked_sub(2)?;
        match marker {
            // SOF0…SOF15, кроме DHT, JPG и DAC.
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                let mut frame = [0u8; 5];
                file.read_exact(&mut frame).ok()?;
                let height = u32::from(u16::from_be_bytes([frame[1], frame[2]]));
                let width = u32::from(u16::from_be_bytes([frame[3], frame[4]]));
                return Some(if turned {
                    (height, width)
                } else {
                    (width, height)
                });
            }
            0xe1 => {
                let mut data = vec![0u8; usize::from(len)];
                file.read_exact(&mut data).ok()?;
                turned |= exif_orientation(&data).is_some_and(|o| (5..=8).contains(&o));
            }
            // Начались данные, а размера не было.
            0xd9 | 0xda => return None,
            _ => {
                file.seek(SeekFrom::Current(i64::from(len))).ok()?;
            }
        }
    }
}

fn exif_orientation(data: &[u8]) -> Option<u16> {
    let tiff = data.strip_prefix(b"Exif\0\0")?;
    let little = tiff.starts_with(b"II");
    let u16_at = |at: usize| {
        let pair = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let quad = tiff.get(4..8)?.try_into().ok()?;
    let start = if little {
        u32::from_le_bytes(quad)
    } else {
        u32::from_be_bytes(quad)
    } as usize;
    let count = usize::from(u16_at(start)?);
    (0..count)
        .map(|index| start + 2 + index * 12)
        .find(|at| u16_at(*at) == Some(0x0112))
        .and_then(|at| u16_at(at + 8))
}

/// Проставляет картинкам страницы размеры и подменяет тяжёлые. С размерами
/// страница не сдвигается, пока картинки грузятся, и место на экране не
/// теряется. `look` получает путь к файлу и возвращает его размер.
pub fn prepare_images(
    html: &str,
    base: &Path,
    mut look: impl FnMut(&Path) -> Option<(u32, u32)>,
) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("<img ") {
        let (before, tag) = rest.split_at(at);
        out.push_str(before);
        let Some(end) = tag_end(tag) else {
            rest = tag;
            break;
        };
        let (tag, after) = tag.split_at(end);
        out.push_str(&prepare_tag(tag, base, &mut look).unwrap_or_else(|| tag.to_string()));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Конец тега: `>` вне кавычек.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    for (at, byte) in tag.bytes().enumerate() {
        match (quote, byte) {
            (None, b'>') => return Some(at + 1),
            (None, b'"' | b'\'') => quote = Some(byte),
            (Some(open), _) if open == byte => quote = None,
            _ => {}
        }
    }
    None
}

fn prepare_tag(
    tag: &str,
    base: &Path,
    look: &mut impl FnMut(&Path) -> Option<(u32, u32)>,
) -> Option<String> {
    let start = tag.find(" src=\"")? + 6;
    let end = start + tag[start..].find('"')?;
    let path = local_path(&tag[start..end], base)?;
    let size = look(&path)?;
    let src = if is_heavy(size) {
        // Время файла в адресе: изменённую картинку WebKit не возьмёт из кэша.
        let time = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|time| format!("?{}", time.as_millis()))
            .unwrap_or_default();
        format!("{LIGHT_SCHEME}:{}{time}", encode_path(&path)?)
    } else {
        tag[start..end].to_string()
    };
    // Размеры, заданные в самой заметке, важнее.
    let sized = [" width=", " height=", " style="]
        .iter()
        .any(|name| tag.contains(name));
    let dims = if sized {
        String::new()
    } else {
        format!(
            r#" width="{}" height="{}" style="height:auto""#,
            size.0, size.1
        )
    };
    Some(format!("{}{src}\"{dims}{}", &tag[..start], &tag[end + 1..]))
}

/// Файл по адресу из `src`. None — адрес не локальный.
fn local_path(src: &str, base: &Path) -> Option<PathBuf> {
    let src = src
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let src = src.strip_prefix("file://").unwrap_or(&src);
    let scheme = src.split(['/', '?', '#']).next().unwrap_or("");
    if src.is_empty() || src.starts_with("//") || scheme.contains(':') {
        return None;
    }
    let src = src.split(['?', '#']).next()?;
    Some(base.join(decode_path(src)?))
}

/// `%D0%BF` → буквы. Лишний `%` остаётся как есть.
pub fn decode_path(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .filter(|pair| pair.iter().all(u8::is_ascii_hexdigit))
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match code {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn encode_path(path: &Path) -> Option<String> {
    let mut out = String::new();
    for byte in path.to_str()?.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn jpeg(orientation: Option<u16>) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2];
        if let Some(value) = orientation {
            let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
            exif.extend(value.to_be_bytes());
            exif.extend([0, 0]);
            out.extend([0xff, 0xe1]);
            out.extend((exif.len() as u16 + 2).to_be_bytes());
            out.extend(exif);
        }
        out.extend([0xff, 0xc2, 0, 17, 8, 0x0b, 0xb8, 0x0f, 0xa0, 3]);
        out.extend([0; 16]);
        out
    }

    #[test]
    fn reads_sizes_from_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(36960u32.to_be_bytes());
        png.extend(3132u32.to_be_bytes());
        assert_eq!(size_of(&mut Cursor::new(&png)), Some((36960, 3132)));
        assert_eq!(size_of(&mut Cursor::new(jpeg(None))), Some((4000, 3000)));
        assert_eq!(size_of(&mut Cursor::new(jpeg(Some(1)))), Some((4000, 3000)));
        assert_eq!(size_of(&mut Cursor::new(jpeg(Some(6)))), Some((3000, 4000)));
        let mut gif = b"GIF89a\x40\x01\xf0\0".to_vec();
        gif.extend([0; 20]);
        assert_eq!(size_of(&mut Cursor::new(gif)), Some((320, 240)));
    }

    #[test]
    fn broken_files_have_no_size() {
        assert_eq!(size_of(&mut Cursor::new(b"text")), None);
        let full = jpeg(Some(6));
        for cut in 0..full.len() - 16 {
            let _ = size_of(&mut Cursor::new(&full[..cut]));
        }
        let mut wild = jpeg(Some(6));
        // Смещение таблицы EXIF за пределы данных.
        let at = wild.windows(4).position(|w| w == b"MM\0\x2a").unwrap() + 4;
        wild[at..at + 4].fill(0xff);
        assert_eq!(size_of(&mut Cursor::new(wild)), Some((4000, 3000)));
    }

    #[test]
    fn heavy_only_when_wide_and_large() {
        assert!(is_heavy((36960, 3132)));
        assert!(is_heavy((4000, 3000)));
        assert!(!is_heavy((3111, 232)));
        assert!(!is_heavy((1000, 20000)));
        assert!(is_heavy((1000, 60000)) && is_huge((1000, 60000)));
        assert!(!is_huge((8000, 6000)));
        assert!(is_too_big((30000, 30000)) && !is_too_big((36960, 3132)));
        assert_eq!(fit((36960, 3132), 600, 320), (600, 51));
        assert_eq!(fit((100, 50), 600, 320), (100, 50));
        assert_eq!(fit((1000, 2000), 600, 320), (160, 320));
    }

    #[test]
    fn images_get_size_and_heavy_ones_are_swapped() {
        let look = |path: &Path| match path.to_str()? {
            "/d/большая схема.png" => Some((36960, 3132)),
            "/d/a&b.png" => Some((100, 50)),
            _ => None,
        };
        let html = "<p><img src=\"%D0%B1%D0%BE%D0%BB%D1%8C%D1%88%D0%B0%D1%8F%20%D1%81%D1%85%D0%B5%D0%BC%D0%B0.png\" alt=\"a>b\" /> x\
                    <img src=\"a&amp;b.png\"><img src=\"blocked:x/a.png\"><img src=\"data:image/png;base64,AA\"></p>";
        let out = prepare_images(html, Path::new("/d"), look);
        assert!(
            out.contains("<img src=\"verst-img:/d/%D0%B1")
                && out.contains(
                    ".png\" width=\"36960\" height=\"3132\" style=\"height:auto\" alt=\"a>b\" /> x"
                ),
            "{out}"
        );
        assert!(out.contains("<img src=\"a&amp;b.png\" width=\"100\" height=\"50\""));
        assert!(out
            .ends_with("<img src=\"blocked:x/a.png\"><img src=\"data:image/png;base64,AA\"></p>"));
    }

    #[test]
    fn own_sizes_and_broken_tags_are_kept() {
        let look = |_: &Path| Some((5000, 5000));
        let out = prepare_images("<img width=\"300\" src=\"a.png\">", Path::new("/d"), look);
        assert_eq!(out, "<img width=\"300\" src=\"verst-img:/d/a.png\">");
        for html in ["<img src=\"a.png", "<img >", "текст", "<img src='a.png'>"] {
            assert_eq!(prepare_images(html, Path::new("/d"), look), html);
        }
    }

    #[test]
    fn path_round_trip() {
        let path = "/мои файлы/100% a#b?.png";
        let encoded = encode_path(Path::new(path)).unwrap();
        assert!(encoded.is_ascii());
        assert_eq!(decode_path(&encoded).as_deref(), Some(path));
    }
}
