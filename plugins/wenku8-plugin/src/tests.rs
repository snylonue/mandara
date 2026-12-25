use super::*;

/// Malformed, zero and overflowing illustration references
/// stay literal and cause no network requests.
#[test]
fn prose_without_valid_marks_does_not_fetch_illustrations() {
    for text in [
        "正文没有插图。",
        "（插图无数字）",
        "（普通括号）[插图无数字](插图3",
        "（插图000）",
        "（插图4294967296）",
    ] {
        let out = prose_to_html_with_images(
            text,
            || panic!("unmarked prose must not fetch the plate page"),
            |_| panic!("unmarked prose must not download images"),
        );
        assert_eq!(out, format!("<p>{text}</p>\n"));
    }
}

/// Fetch the plate list once and reuse the original numbering
/// even for repeated, out-of-order marks.
#[test]
fn prose_fetches_only_referenced_plates_in_original_numbering() {
    let mut page_fetches = 0;
    let mut downloads = Vec::new();
    let out = prose_to_html_with_images(
        "前文（插图005）后文\n\n[插圖 2]\n(插画5)",
        || {
            page_fetches += 1;
            (1..=16).map(|i| format!("https://a/{i}.jpg")).collect()
        },
        |url| {
            downloads.push(url.to_string());
            Some(figure_html(
                &format!("/api/images/{}", downloads.len()),
                None,
            ))
        },
    );
    assert_eq!(page_fetches, 1);
    assert_eq!(downloads, ["https://a/5.jpg", "https://a/2.jpg"]);
    assert_eq!(
        out,
        "<p>前文</p>\n<figure><img src=\"/api/images/1\"/></figure>\n<p>后文</p>\n<figure><img src=\"/api/images/2\"/></figure>\n<figure><img src=\"/api/images/1\"/></figure>\n",
    );
}

/// Two plate numbers sharing a URL render twice but trigger just one image download.
#[test]
fn prose_deduplicates_different_marks_resolving_to_the_same_url() {
    let mut downloads = 0;
    let out = prose_to_html_with_images(
        "（插图001）（插图002）",
        || vec!["https://a/shared.jpg".into(); 2],
        |_| {
            downloads += 1;
            Some(figure_html("/api/images/shared", None))
        },
    );
    assert_eq!(downloads, 1);
    assert_eq!(out.matches("/api/images/shared").count(), 2);
}

/// A failed download reuses the escaped remote URL for subsequent references without retrying.
#[test]
fn failed_image_download_keeps_remote_url_without_repeating_it() {
    let mut downloads = 0;
    let out = prose_to_html_with_images(
        "（插图001）\n\n（插图001）",
        || vec!["https://a/1.jpg?x=1&y=2".into()],
        |_| {
            downloads += 1;
            None
        },
    );
    assert_eq!(downloads, 1);
    assert_eq!(out.matches("https://a/1.jpg?x=1&amp;y=2").count(), 2);
}

/// An empty plate list leaves every marker readable without attempting any downloads.
#[test]
fn unavailable_plate_page_preserves_marks_without_image_downloads() {
    let mut page_fetches = 0;
    let out = prose_to_html_with_images(
        "（插图005）\n（插图003）",
        || {
            page_fetches += 1;
            Vec::new()
        },
        |_| panic!("missing plate URLs must not download images"),
    );
    assert_eq!(page_fetches, 1);
    assert_eq!(out, "<p>（插图005）</p>\n<p>（插图003）</p>\n");
}

/// Out-of-range marks use plate order until the available images run out, then remain literal.
#[test]
fn fallback_marks_download_only_resolved_images() {
    let mut downloads = Vec::new();
    let out = prose_to_html_with_images(
        "（插图009）（插图008）（插图007）",
        || vec!["https://a/1.jpg".into(), "https://a/2.jpg".into()],
        |url| {
            downloads.push(url.to_string());
            Some(figure_html(url, None))
        },
    );
    assert_eq!(downloads, ["https://a/1.jpg", "https://a/2.jpg"]);
    assert_eq!(
        out,
        concat!(
            "<figure><img src=\"https://a/1.jpg\"/></figure>\n",
            "<figure><img src=\"https://a/2.jpg\"/></figure>\n",
            "<p>（插图007）</p>\n"
        )
    );
}

#[test]
fn skipped_illustration_only_volume_keeps_its_identity_but_is_unavailable() {
    let volumes = parse_toc(
        r#"<td class="vcss">第一卷</td>
        <td class="ccss"><a href="reader.php?aid=1&amp;cid=1">插图</a></td>
        <td class="vcss">第二卷</td>
        <td class="ccss"><a href="reader.php?aid=1&amp;cid=3">正文</a></td>"#,
    )
    .unwrap();
    let mut toc = TocInfo {
        order: build_order(&volumes, Placement::Skip),
        volumes,
    };
    let options: Vec<_> = toc
        .volume_options("1", None)
        .map(|(_, option)| option)
        .collect();
    assert_eq!(options.len(), 2);
    assert!(!options[0].available);
    assert!(options[1].available);
    assert_eq!(options[1].id, "wenku8:volume:1:3");
    assert_eq!(toc.volume_options("1", Some(9)).count(), 0);
    toc.order = build_order(&toc.volumes, Placement::End);
    let mut selected = toc.volume_options("1", Some(1));
    let (_, first) = selected.next().unwrap();
    assert_eq!(first.id, options[0].id);
    assert!(first.available);
    assert!(selected.next().is_none());
}

/// Moving or skipping illustration chapters affects only their own volume's chapter count.
#[test]
fn parses_volume_titles_and_counts() {
    let html = "<td class=\"vcss\">第一卷 相遇</td>\
                    <td class=\"ccss\"><a href=\"reader.php?aid=1&amp;cid=1\">序章</a></td>\
                    <td class=\"ccss\"><a href=\"reader.php?aid=1&amp;cid=2\">第一章</a></td>\
                    <td class=\"vcss\">第二卷 觉醒</td>\
                    <td class=\"ccss\"><a href=\"reader.php?aid=1&amp;cid=3\">第一章</a></td>\
                    <td class=\"ccss\"><a href=\"reader.php?aid=1&amp;cid=4\">插图</a></td>";
    let vols = parse_toc(html).unwrap();
    assert_eq!(vols.len(), 2);
    assert_eq!(vols[0].title, "第一卷 相遇");
    assert_eq!(vols[1].title, "第二卷 觉醒");

    // Per-volume counts under the default `end` placement (插图
    // stays in its volume, at the end).
    let order = build_order(&vols, Placement::End);
    let mut counts = vec![0u32; vols.len()];
    for c in &order {
        counts[c.volume] += 1;
    }
    assert_eq!(counts, vec![2, 2]);
    assert_eq!(order.last().unwrap().title, "第2卷 插图");
    // `skip` drops the plate chapters from their volume's count.
    let order = build_order(&vols, Placement::Skip);
    let mut counts = vec![0u32; vols.len()];
    for c in &order {
        counts[c.volume] += 1;
    }
    assert_eq!(counts, vec![2, 1]);
}

/// The original chapter anchor identifies a volume even if its illustration chapter is hidden.
#[test]
fn volume_identity_is_independent_of_illustration_placement() {
    let html = r#"<td class="vcss">卷一</td><td class="ccss"><a href="reader.php?cid=10">第一章</a></td><td class="ccss"><a href="reader.php?cid=5">插图</a></td>"#;
    let vols = parse_toc(html).unwrap();
    let id = volume_anchor(&vols[0]).unwrap();
    for placement in [Placement::End, Placement::Front, Placement::Skip] {
        let order = build_order(&vols, placement);
        assert!(order.iter().any(|c| c.cid == 10));
        assert_eq!(volume_anchor(&vols[0]), Some(id));
    }
    assert_eq!(id, 5);
    assert_eq!(
        parse_volume_id("wenku8:volume:3617:5"),
        Some(("3617".into(), 5))
    );
}

/// Bracket and spelling variants yield the plate number and leave the following UTF-8 text intact.
#[test]
fn illustration_marks_return_the_number_and_next_byte_offset() {
    for (text, mark, number, rest) in [
        ("前文（插图009）结束", '（', 9, "结束"),
        ("a[插圖 12]b（插画3）c", '[', 12, "b（插画3）c"),
        ("a[插圖 12]b（插画3）c", '（', 3, "c"),
    ] {
        let (n, end) = parse_illustration_mark(text, text.find(mark).unwrap()).unwrap();
        assert_eq!(n, number, "{text}");
        assert_eq!(&text[end..], rest, "{text}");
    }
}

/// Prose with no images escapes HTML metacharacters and preserves paragraph boundaries.
#[test]
fn prose_is_paragraph_wrapped_and_escaped() {
    let out = prose_to_html_with_images("第一段。<>&\n\n第二段。", Vec::new, |_| None);
    assert_eq!(out, "<p>第一段。&lt;&gt;&amp;</p>\n<p>第二段。</p>\n");
}
