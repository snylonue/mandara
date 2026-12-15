use super::*;

/// Arabic and Chinese chapter numbers both split prose without repeating headings in the body.
#[test]
fn splits_chinese_chapters() {
    let text = "第1章 开始\n正文一\n正文二\n\n第十二章 结束\n正文三\n";
    let (_t, chapters) = split_chapters(text, "book.txt");
    assert_eq!(chapters.len(), 2);
    assert_eq!(chapters[0].title, "第1章 开始");
    assert_eq!(chapters[0].content, "<p>正文一<br/>正文二</p>\n");
    assert_eq!(chapters[1].title, "第十二章 结束");
    assert_eq!(chapters[1].content, "<p>正文三</p>\n");
}

/// Long headings remain intact in both the chapter and its navigation entry.
#[test]
fn long_headings_start_chapters_and_survive_in_the_toc() {
    let heading = format!("第二章 {}", "漫长的旅途".repeat(20));
    let text = format!("第一章 出发\n正文一\n{heading}\n正文二");
    let book = parse(text.as_bytes(), "旅途.txt").unwrap();
    assert_eq!(book.chapters.len(), 2);
    assert_eq!(book.chapters[1].title, heading);
    assert_eq!(book.toc[1].title, heading);
    assert_eq!(book.chapters[1].content, "<p>正文二</p>\n");
}

/// Opening prose becomes a preface exactly once and shifts the first numbered chapter's TOC index.
#[test]
fn preserves_introductory_prose_before_the_first_heading() {
    let text = "很久以前，有一座城。\n\n第一章 出发\n他推开了门。";
    let book = parse(text.as_bytes(), "旅途.txt").unwrap();
    assert_eq!(book.chapters.len(), 2);
    assert_eq!(book.chapters[0].title, "前言");
    assert_eq!(book.chapters[1].title, "第一章 出发");
    assert_eq!(book.toc[1].idx, Some(1));
    let prose: String = book.chapters.iter().map(|c| c.content.as_str()).collect();
    assert_eq!(prose.matches("很久以前，有一座城。").count(), 1);
    assert_eq!(prose.matches("他推开了门。").count(), 1);
    assert!(prose.find("很久以前").unwrap() < prose.find("他推开了门").unwrap());
}

/// Leading whitespace alone must not introduce a preface or shift chapter zero.
#[test]
fn whitespace_before_a_heading_does_not_create_a_chapter() {
    let book = parse("\n　\t\r\n第一章 出发\n正文".as_bytes(), "旅途.txt").unwrap();
    assert_eq!(book.chapters.len(), 1);
    assert_eq!(book.chapters[0].title, "第一章 出发");
    assert_eq!(book.toc[0].idx, Some(0));
}

/// Recognize ordinal, English and prologue headings without
/// splitting ordinary sentences starting with 第.
#[test]
fn heading_heuristics() {
    assert!(is_heading("第1章 出发"));
    assert!(is_heading("第一百二十三章"));
    assert!(is_heading("Chapter 12"));
    assert!(is_heading("VOL.02"));
    assert!(is_heading("楔子"));
    assert!(!is_heading("这是一段正文"));
    assert!(!is_heading("第一个故事讲完了")); // no chapter suffix
    assert!(!is_heading("第 一 次 遇见")); // suffix check absent
}

/// A legacy Chinese byte sequence must decode to the original text, including punctuation.
#[test]
fn decodes_gb18030() {
    // GB18030 bytes for "你好，世界"
    let bytes = [0xc4, 0xe3, 0xba, 0xc3, 0xa3, 0xac, 0xca, 0xc0, 0xbd, 0xe7];
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded, "你好，世界");
}
