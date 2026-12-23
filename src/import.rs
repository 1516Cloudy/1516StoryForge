use regex::Regex;
use std::sync::OnceLock;

use crate::error::{ApiError, ApiResult};

pub const MAX_NOVEL_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_CHAPTERS: usize = 2000;

#[derive(Debug)]
pub struct ParsedChapter {
    pub title: String,
    pub content: String,
}

/// Splits on explicit headings without dropping a byte of the normalized source.
/// Long unstructured text falls back to paragraphs at roughly 6,000 characters.
pub fn split_chapters(content: &str) -> ApiResult<Vec<ParsedChapter>> {
    if content.len() > MAX_NOVEL_BYTES {
        return Err(ApiError::bad("小说不能超过 10 MB"));
    }
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    if content.trim().is_empty() {
        return Err(ApiError::bad("小说内容不能为空"));
    }
    static HEADING: OnceLock<Regex> = OnceLock::new();
    let regex = HEADING.get_or_init(|| Regex::new(
        r"(?im)^[ \t]{0,3}(?:(?:#{1,6}[ \t]+)?(?:第[ \t]*[零〇一二三四五六七八九十百千万两0-9]+[ \t]*[章回节卷部集][^\r\n]{0,120}|chapter[ \t]+(?:[0-9]+|[ivxlcdm]+)[^\r\n]{0,120})|#{1,6}[ \t]+[^\r\n]{1,120})[ \t]*\r?$"
    ).expect("valid chapter regex"));
    let headings: Vec<_> = regex.find_iter(content).collect();
    let mut chapters = Vec::new();
    if headings.is_empty() {
        split_unstructured(content, &mut chapters);
    } else {
        if headings[0].start() > 0 && !content[..headings[0].start()].trim().is_empty() {
            chapters.push(ParsedChapter {
                title: "序章".into(),
                content: content[..headings[0].start()].into(),
            });
        }
        for (index, heading) in headings.iter().enumerate() {
            // Leading whitespace before the first heading belongs to that chapter.
            let start = if index == 0 && chapters.is_empty() {
                0
            } else {
                heading.start()
            };
            let end = headings.get(index + 1).map_or(content.len(), |h| h.start());
            let title = heading
                .as_str()
                .trim()
                .trim_start_matches('#')
                .trim()
                .to_owned();
            chapters.push(ParsedChapter {
                title,
                content: content[start..end].to_owned(),
            });
        }
    }
    if chapters.len() > MAX_CHAPTERS {
        return Err(ApiError::bad("章节数不能超过 2000，请分批导入"));
    }
    Ok(chapters)
}

fn split_unstructured(content: &str, chapters: &mut Vec<ParsedChapter>) {
    const TARGET: usize = 6000;
    let mut remaining = content;
    while !remaining.is_empty() {
        let boundary = remaining.char_indices().nth(TARGET).map(|(i, _)| i);
        let end = match boundary {
            None => remaining.len(),
            Some(limit) => {
                let prefix = &remaining[..limit];
                let minimum = prefix.char_indices().nth(TARGET / 2).map_or(0, |(i, _)| i);
                prefix
                    .rfind('\n')
                    .filter(|i| *i >= minimum)
                    .map_or(limit, |i| i + 1)
            }
        };
        chapters.push(ParsedChapter {
            title: format!("第{}章", chapters.len() + 1),
            content: remaining[..end].to_owned(),
        });
        remaining = &remaining[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_headings_preserve_preface_crlf_and_last_line() {
        let input =
            "序言\r\n献给读者。\r\n\r\n第一章 雾中的信\r\n原文甲\r\n\r\n## 第2章 夜航\r\n原文乙";
        let chapters = split_chapters(input).unwrap();
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].title, "序章");
        assert_eq!(chapters[2].title, "第2章 夜航");
        assert_eq!(
            chapters
                .iter()
                .map(|c| c.content.as_str())
                .collect::<String>(),
            input
        );
    }

    #[test]
    fn english_headings_ignore_mid_sentence_mentions() {
        let input =
            "  \nChapter 1: Arrival\nI mention chapter 2 here.\nCHAPTER II: Departure\nFin.";
        let chapters = split_chapters(input).unwrap();
        assert_eq!(chapters.len(), 2);
        assert_eq!(
            chapters
                .iter()
                .map(|c| c.content.as_str())
                .collect::<String>(),
            input
        );
    }

    #[test]
    fn unstructured_unicode_splits_without_losing_content() {
        let input = "雨落在青石板上。\n".repeat(1800);
        let chapters = split_chapters(&input).unwrap();
        assert!(chapters.len() > 1);
        assert_eq!(
            chapters
                .iter()
                .map(|c| c.content.as_str())
                .collect::<String>(),
            input
        );
        assert!(chapters.iter().all(|c| !c.content.is_empty()));
    }

    #[test]
    fn spaced_chinese_and_markdown_titles_are_chapter_boundaries() {
        let input = "题记\n第 1 回 来信\n她接过信封。\n## 钟楼之夜\n午夜，钟声响起。";
        let chapters = split_chapters(input).unwrap();
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[1].title, "第 1 回 来信");
        assert_eq!(chapters[2].title, "钟楼之夜");
        assert_eq!(
            chapters
                .iter()
                .map(|c| c.content.as_str())
                .collect::<String>(),
            input
        );
    }

    #[test]
    fn empty_and_oversized_inputs_are_rejected() {
        assert!(split_chapters(" \r\n").is_err());
        assert!(split_chapters(&"x".repeat(MAX_NOVEL_BYTES + 1)).is_err());
    }
}
