use crate::capture;

pub(crate) fn clean_text(text: &str) -> String {
    normalize_japanese_spacing(&text.replace("\r\n", "\n").replace('\r', "\n"))
        .trim()
        .to_string()
}

fn normalize_japanese_spacing(text: &str) -> String {
    text.split('\n')
        .map(normalize_japanese_line_spacing)
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_japanese_line_spacing(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut normalized = String::with_capacity(line.len());
    let mut previous_non_space = None;
    let mut index = 0;

    while index < chars.len() {
        if is_inline_space(chars[index]) {
            let start = index;
            while index < chars.len() && is_inline_space(chars[index]) {
                index += 1;
            }

            let next_non_space = chars.get(index).copied();
            if !previous_non_space
                .zip(next_non_space)
                .is_some_and(|(previous, next)| {
                    is_japanese_spacing_char(previous) && is_japanese_spacing_char(next)
                })
            {
                normalized.extend(chars[start..index].iter().copied());
            }
            continue;
        }

        normalized.push(chars[index]);
        previous_non_space = Some(chars[index]);
        index += 1;
    }

    normalized
}

fn is_inline_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\u{3000}')
}

fn is_japanese_spacing_char(character: char) -> bool {
    matches!(
        character as u32,
        0x3000..=0x303f // Japanese punctuation and iteration marks
            | 0x3040..=0x30ff // Hiragana and Katakana
            | 0x31f0..=0x31ff // Katakana extensions
            | 0x3400..=0x4dbf // CJK extension A
            | 0x4e00..=0x9fff // CJK unified ideographs
            | 0xf900..=0xfaff // CJK compatibility ideographs
            | 0xff01..=0xff65 // Full-width Japanese punctuation/forms
            | 0xff66..=0xff9f // Half-width Katakana
    )
}

/// Estimated advance width of one glyph at the given font size, in pixels.
fn glyph_advance(character: char, size: f32) -> f32 {
    if is_wide_glyph(character) {
        // CJK characters are essentially square (1.0 ratio)
        size
    } else if character.is_whitespace() {
        // Spaces are narrower (0.3 ratio)
        size * 0.3
    } else {
        // Latin/Numbers are roughly 0.55-0.6 ratio
        size * 0.58
    }
}

fn is_wide_glyph(character: char) -> bool {
    matches!(
        character as u32,
        0x2e80..=0x9fff // CJK radicals through CJK unified ideographs
            | 0xac00..=0xd7af // Hangul syllables
            | 0xf900..=0xfaff // CJK compatibility ideographs
            | 0xfe30..=0xfe4f // CJK compatibility forms
            | 0xff01..=0xff60 // Full-width forms
            | 0xffe0..=0xffe6 // Full-width signs
            | 0x1f300..=0x1faff // Emoji
    )
}

/// Places one unbreakable unit (a Latin word or a single ideographic glyph) on the current line,
/// moving it down as a whole and splitting it only when it is wider than a full line.
fn place_unit(mut width: f32, used: &mut f32, lines: &mut f32, available_w: f32) {
    if *used > 0.0 && *used + width > available_w {
        *lines += 1.0;
        *used = 0.0;
    }
    while width > available_w {
        width -= available_w;
        *lines += 1.0;
    }
    *used = (*used + width).min(available_w);
}

/// Counts the lines Slint's `word-wrap` needs for one logical line.
///
/// The Unicode line breaking rules keep Latin words together but allow a break between any two
/// CJK or Hangul characters. Treating Korean and Japanese text as whole words over-counted the
/// lines and shrank the fitted font far below the size the overlay could hold, so ideographic
/// glyphs are placed one by one and everything else is accumulated into a word.
fn wrapped_line_count(line: &str, available_w: f32, size: f32) -> f32 {
    let mut lines = 1.0;
    let mut used = 0.0;
    let mut word = 0.0;

    for character in line.chars() {
        if is_wide_glyph(character) {
            if word > 0.0 {
                place_unit(word, &mut used, &mut lines, available_w);
                word = 0.0;
            }
            place_unit(
                glyph_advance(character, size),
                &mut used,
                &mut lines,
                available_w,
            );
        } else if character.is_whitespace() {
            if word > 0.0 {
                place_unit(word, &mut used, &mut lines, available_w);
                word = 0.0;
            }
            // A break at a space keeps the space on the line it ends.
            used = (used + glyph_advance(character, size)).min(available_w);
        } else {
            word += glyph_advance(character, size);
        }
    }

    if word > 0.0 {
        place_unit(word, &mut used, &mut lines, available_w);
    }

    lines
}

pub(crate) fn calculate_font_size(text: &str, width: f32, height: f32, max_size: f32) -> f32 {
    if text.is_empty() {
        return max_size;
    }

    // Match the text bounds in overlay.slint: a 4px inset on every side, with the text
    // flowing under the close button. The extra margin keeps glyph edges off the clip.
    let available_w = (width - 12.0).max(1.0);
    let available_h = (height - 12.0).max(1.0);

    // "Searching..." may grow slightly past the configured size, but never past the box.
    let max_size = if text.starts_with("Searching...") {
        (max_size * 1.1).min(available_h)
    } else {
        max_size
    };

    // Helper closure to check if text fits at a given font size
    let fits = |size: f32| -> bool {
        // Slint draws with the font's own line height (about 1.2-1.5em depending on the
        // face), so a generous estimate is what keeps the last line from being clipped.
        let line_height_est = size * 1.45;
        let mut total_height = 0.0;

        for line in text.lines() {
            total_height += wrapped_line_count(line, available_w, size) * line_height_est;
            if total_height > available_h {
                return false;
            }
        }
        total_height <= available_h
    };

    // Binary search for the best font size (8.0 to max_size)
    // This provides much better precision and performance than linear search.
    let mut low = 8.0;
    let mut high = max_size.max(low);
    let mut best_size = low;

    // Fast-path: check if max_size already fits
    if fits(high) {
        return high;
    }

    // Binary search for precision (8 iterations = ~0.25px precision for range 8-72)
    for _ in 0..8 {
        let mid = (low + high) / 2.0;
        if fits(mid) {
            best_size = mid;
            low = mid;
        } else {
            high = mid;
        }
    }

    // Round to 0.5 for stability and clean appearance
    (best_size * 2.0).round() / 2.0
}

pub(crate) fn rgba_to_slint_image(rgba: image::RgbaImage) -> slint::Image {
    slint::Image::from_rgba8(rgba_pixel_buffer(&rgba))
}

pub(crate) fn rgba_pixel_buffer(rgba: &image::RgbaImage) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let (width, height) = rgba.dimensions();
    slint::SharedPixelBuffer::clone_from_slice(rgba.as_raw(), width, height)
}

pub(crate) fn format_color_values(color: &image::Rgba<u8>) -> (String, String) {
    (
        format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2]),
        format!("({}, {}, {})", color[0], color[1], color[2]),
    )
}

pub(crate) fn color_toolbar_tooltip(color: &image::Rgba<u8>) -> String {
    let (hex, decimal) = format_color_values(color);
    format!("HEX: {hex} | DEC: {decimal}")
}

pub(crate) fn color_selection_tooltip(color: &image::Rgba<u8>) -> String {
    let (hex, decimal) = format_color_values(color);
    format!("HEX: {hex}\nDEC: {decimal}")
}

pub(crate) fn color_preview(color: &image::Rgba<u8>) -> slint::Color {
    slint::Color::from_rgb_u8(color[0], color[1], color[2])
}

fn ruler_corners(rect: capture::CaptureRect) -> ((i32, i32), (i32, i32), (i32, i32), (i32, i32)) {
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    (
        (rect.x, rect.y),
        (right, rect.y),
        (right, bottom),
        (rect.x, bottom),
    )
}

pub(crate) fn ruler_toolbar_tooltip(rect: capture::CaptureRect) -> String {
    let (top_left, top_right, bottom_right, bottom_left) = ruler_corners(rect);
    format!(
        "TL ({},{})  TR ({},{})  BR ({},{})  BL ({},{})  |  W {}  H {}",
        top_left.0,
        top_left.1,
        top_right.0,
        top_right.1,
        bottom_right.0,
        bottom_right.1,
        bottom_left.0,
        bottom_left.1,
        rect.width,
        rect.height,
    )
}

pub(crate) fn ruler_selection_lines(rect: capture::CaptureRect) -> (String, String) {
    let (top_left, top_right, bottom_right, bottom_left) = ruler_corners(rect);
    (
        format!(
            "TL ({},{})  TR ({},{})",
            top_left.0, top_left.1, top_right.0, top_right.1
        ),
        format!(
            "BL ({},{})  BR ({},{})  |  W {}  H {}",
            bottom_left.0, bottom_left.1, bottom_right.0, bottom_right.1, rect.width, rect.height,
        ),
    )
}

pub(crate) fn ruler_clipboard_text(rect: capture::CaptureRect) -> String {
    let (top_left, top_right, bottom_right, bottom_left) = ruler_corners(rect);
    format!(
        "Top-left: ({}, {})\nTop-right: ({}, {})\nBottom-right: ({}, {})\nBottom-left: ({}, {})\nWidth: {}\nHeight: {}",
        top_left.0,
        top_left.1,
        top_right.0,
        top_right.1,
        bottom_right.0,
        bottom_right.1,
        bottom_left.0,
        bottom_left.1,
        rect.width,
        rect.height,
    )
}

#[cfg(test)]
mod text_tests {
    use super::{
        calculate_font_size, clean_text, ruler_clipboard_text, ruler_selection_lines,
        ruler_toolbar_tooltip, wrapped_line_count,
    };
    use crate::capture::CaptureRect;

    #[test]
    fn breaks_ideographic_text_between_characters() {
        // 10 Hangul syllables: a line that holds 5 glyphs needs two lines, not ten.
        assert_eq!(wrapped_line_count("가나다라마바사아자차", 50.0, 10.0), 2.0);
        // Latin words stay together, so "aa bb" needs one line per word here.
        assert_eq!(wrapped_line_count("aa bb", 12.0, 10.0), 2.0);
        // A single word wider than the line is split, matching word-wrap's fallback.
        assert_eq!(wrapped_line_count("aaaa", 11.6, 10.0), 2.0);
    }

    #[test]
    fn roomy_box_keeps_the_requested_font_size() {
        // Korean breaks between syllables, so a roomy overlay must not shrink the text.
        let korean = "안녕하세요 반갑습니다 오늘도 좋은 하루 되세요";
        assert_eq!(calculate_font_size(korean, 400.0, 120.0, 32.0), 32.0);
    }

    #[test]
    fn fitted_font_size_stays_inside_the_overlay_text_box() {
        let text = "これは文字サイズの自動調整を確認するための長いテキストです。";
        let small = calculate_font_size(text, 160.0, 80.0, 48.0);
        let large = calculate_font_size(text, 480.0, 240.0, 48.0);
        assert!((8.0..=48.0).contains(&small));
        assert!((8.0..=48.0).contains(&large));
        assert!(large > small);
        // A short line keeps the requested size while there is room for it.
        assert_eq!(calculate_font_size("あ", 200.0, 100.0, 48.0), 48.0);
    }

    #[test]
    fn removes_spaces_inserted_between_japanese_characters() {
        assert_eq!(
            clean_text("コ ミ ュ ニ テ ィ 活 動 の 理 解 獲 得"),
            "コミュニティ活動の理解獲得"
        );
    }

    #[test]
    fn preserves_line_breaks_and_latin_word_spacing() {
        assert_eq!(
            clean_text("日 本 AI  tool\r\n次 の 行"),
            "日本 AI  tool\n次の行"
        );
    }

    #[test]
    fn formats_all_ruler_corners_and_dimensions() {
        let rect = CaptureRect {
            x: -120,
            y: 45,
            width: 320,
            height: 180,
        };

        assert_eq!(
            ruler_toolbar_tooltip(rect),
            "TL (-120,45)  TR (200,45)  BR (200,225)  BL (-120,225)  |  W 320  H 180"
        );
        assert_eq!(
            ruler_selection_lines(rect),
            (
                "TL (-120,45)  TR (200,45)".to_string(),
                "BL (-120,225)  BR (200,225)  |  W 320  H 180".to_string(),
            )
        );
        assert_eq!(
            ruler_clipboard_text(rect),
            "Top-left: (-120, 45)\nTop-right: (200, 45)\nBottom-right: (200, 225)\nBottom-left: (-120, 225)\nWidth: 320\nHeight: 180"
        );
    }
}
