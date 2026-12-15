//! Plain-text book parsing: encoding detection + chapter splitting.
//!
//! Encodings: UTF-8 (BOM or valid), UTF-16 (BOM), otherwise GB18030 (common
//! for Chinese light novels downloaded as txt).

use crate::error::Result;
use mandara_core::ext::BookExt;
use mandara_core::model::TocNode;

use crate::{ParsedBook, ParsedChapter, htmlize};

const HEADING_SUFFIXES: [char; 7] = ['章', '节', '回', '卷', '部', '篇', '集'];
const EXACT_HEADINGS: [&str; 12] = [
    "序章",
    "序言",
    "楔子",
    "前言",
    "尾声",
    "终章",
    "后记",
    "番外",
    "间章",
    "幕间",
    "人物介绍",
    "出场人物",
];

/// Parse txt bytes into a normalized book.
pub fn parse(bytes: &[u8], filename: &str) -> Result<ParsedBook> {
    let text = decode(bytes)?;
    let (title, chapters) = split_chapters(&text, filename);
    let toc = chapters
        .iter()
        .enumerate()
        .map(|(i, c)| TocNode {
            title: c.title.clone(),
            idx: Some(i as u32),
            frag: None,
            children: Vec::new(),
        })
        .collect();
    Ok(ParsedBook {
        title,
        authors: Vec::new(),
        description: None,
        cover_url: None,
        cover: None, // plain text has no cover
        images: Vec::new(),
        chapters,
        toc,
        ext: BookExt::default(),
    })
}

/// Decode bytes into text, detecting the encoding.
fn decode(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok(String::from_utf8(bytes[3..].to_vec())?);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _enc, _had_errors) = encoding_rs::UTF_16LE.decode(bytes);
        return Ok(cow.into_owned());
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(s.to_string());
    }
    // Not valid utf-8: assume GB18030 (superset of GBK). This covers most
    // Chinese-shifted-JIS-era txt files floating around.
    let (cow, _enc, _had_errors) = encoding_rs::GB18030.decode(bytes);
    let mut s = cow.into_owned();
    // strip a possible replacement char if decoding was hopeless
    if s.starts_with('\u{FFFD}') {
        s = s.trim_start_matches('\u{FFFD}').to_string();
    }
    Ok(s)
}

/// Split text into chapters. Lines that look like chapter headings start a
/// new chapter; everything else is appended to the current one.
fn split_chapters(text: &str, filename: &str) -> (String, Vec<ParsedChapter>) {
    let title = filename
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(filename)
        .to_string();
    let mut chapters = Vec::new();
    let mut heading = None;
    let mut body = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_heading(trimmed) {
            // Preserve empty titled chapters, but not a blank preamble.
            if heading.is_some() || !body.trim().is_empty() {
                chapters.push(ParsedChapter {
                    linear: true,
                    title: heading.unwrap_or("前言").to_owned(),
                    content: htmlize::text_to_html(&body),
                });
            }
            body.clear();
            heading = Some(trimmed);
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    chapters.push(ParsedChapter {
        linear: true,
        title: heading.unwrap_or(&title).to_owned(),
        content: htmlize::text_to_html(&body),
    });
    (title, chapters)
}

/// Heuristic for "does this line look like a chapter heading?"
fn is_heading(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    // Chapter-heading patterns for CJK light novels: an ordinal marker
    // followed by digits/CJK numerals and a unit suffix (chapter/section/
    // volume), as well as western "Chapter N" / "VOL.N" forms.
    // NOTE: the ordinal marker is 3 UTF-8 bytes, so slicing is char-safe.
    if line.starts_with('第') && line.len() > 3 {
        let rest = &line[3..];
        let han = [
            '零', '一', '二', '三', '四', '五', '六', '七', '八', '九', '十', '百', '千', '万',
            '两',
        ];
        let mut idx = 0;
        for ch in rest.chars() {
            if ch.is_ascii_digit() || ch.is_ascii_whitespace() || han.contains(&ch) {
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        if idx == 0 {
            return false;
        }
        let tail = &rest[idx..];
        return tail
            .chars()
            .next()
            .is_some_and(|c| HEADING_SUFFIXES.contains(&c));
    }
    // Chapter N / VOL.1 / Vol 01 (char-safe comparison: lines may start
    // with multi-byte characters)
    if starts_with_ascii_case_insensitive(line, "chapter") {
        return line
            .chars()
            .nth(7)
            .is_some_and(|c| c.is_ascii_digit() || c.is_whitespace());
    }
    if starts_with_ascii_case_insensitive(line, "vol") {
        return line
            .chars()
            .nth(3)
            .is_some_and(|c| c.is_ascii_digit() || c.is_whitespace() || c == '.');
    }
    EXACT_HEADINGS.contains(&line)
}

/// Case-insensitive ASCII prefix check that never splits a UTF-8 char.
fn starts_with_ascii_case_insensitive(line: &str, prefix: &str) -> bool {
    let mut chars = line.chars();
    prefix
        .chars()
        .all(|p| chars.next().is_some_and(|c| c.eq_ignore_ascii_case(&p)))
}

#[cfg(test)]
mod tests;
