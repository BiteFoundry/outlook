use super::*;
use crate::models::RichSpan;

fn spans_to_plain(spans: &[RichSpan]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

fn sample_attachment(id: &str, name: &str, content_id: Option<&str>) -> MailAttachment {
    MailAttachment {
        id: id.to_string(),
        name: name.to_string(),
        content_type: "application/octet-stream".to_string(),
        size: 128,
        is_inline: content_id.is_some(),
        content_id: content_id.map(str::to_string),
        content_bytes_b64: None,
    }
}

#[test]
fn parse_message_blocks_cache_hit_and_lru_eviction() {
    let html = "<p>Hello <b>Outlook</b></p>";
    let atts = vec![sample_attachment("a1", "spec.pdf", None)];

    let expected = parse_message_blocks_uncached(html, &atts);
    let first = parse_message_blocks(html, &atts);
    let second = parse_message_blocks(html, &atts);
    assert_eq!(first, expected);
    assert_eq!(second, expected);

    let mut cache = HtmlParseCache::<OutlookCustom>::new(DEFAULT_CACHE_CAPACITY);
    for i in 0..DEFAULT_CACHE_CAPACITY {
        cache.insert((i as u64, i as u64), Arc::from(Vec::new()));
    }
    assert!(cache.get(&(0, 0)).is_some());
    cache.insert((99999, 99999), Arc::from(Vec::new()));
    assert!(cache.get(&(0, 0)).is_some());
    assert!(cache.get(&(1, 1)).is_none());
}

#[test]
fn strips_email_noise_and_tracking_pixels() {
    let html = r#"
        <head>
            <title>Hidden Title</title>
            <style>.foo { color: red; }</style>
            <meta charset="utf-8">
        </head>
        <xml><o:DocumentProperties><o:Author>Bot</o:Author></o:DocumentProperties></xml>
        <div style="display:none;max-height:0px;">Preheader preview noise</div>
        <p>Actual email body<o:p></o:p></p>
        <img src="https://track.example.com/open.gif" width="1" height="1">
        <img src="https://track.example.com/pixel.png" style="width: 1px; height: 1px;">
        <img src="https://track.example.com/hidden.png" style="display: none;">
        <script>alert(1)</script>
        <img src="cid:<image001.png@01DB1234>" width="400" height="200">
    "#;
    let blocks = parse_message_blocks(html, &[]);
    let plain = blocks_to_plain(&blocks);
    assert!(!plain.contains("Hidden Title"));
    assert!(!plain.contains("color: red"));
    assert!(!plain.contains("Preheader"));
    assert!(!plain.contains("alert(1)"));
    assert!(plain.contains("Actual email body"));

    let imgs: Vec<&RichBlock> = blocks
        .iter()
        .filter(|b| matches!(b, RichBlock::InlineImageChip { .. }))
        .collect();
    assert_eq!(imgs.len(), 1);
    match imgs[0] {
        RichBlock::InlineImageChip {
            src,
            content_id,
            index,
        } => {
            assert_eq!(src, "cid:<image001.png@01DB1234>");
            assert_eq!(content_id.as_deref(), Some("image001.png@01DB1234"));
            assert_eq!(*index, 0);
        }
        _ => unreachable!(),
    }
}

#[test]
fn flattens_layout_tables_and_preserves_data_tables() {
    let html = r#"
        <table role="presentation">
            <tr><td><h1>Newsletter Title</h1></td></tr>
            <tr><td>
                <table>
                    <tr><td>
                        <p>Intro paragraph</p>
                        <table>
                            <thead><tr><th>Service</th><th>Status</th></tr></thead>
                            <tbody>
                                <tr><td>Mail</td><td>Healthy</td></tr>
                                <tr><td>Calendar</td><td>Degraded</td></tr>
                            </tbody>
                        </table>
                    </td></tr>
                </table>
            </td></tr>
        </table>
    "#;
    let blocks = parse_message_blocks(html, &[]);
    assert!(matches!(blocks[0], RichBlock::Heading { level: 1, .. }));
    assert!(matches!(blocks[1], RichBlock::Paragraph(_)));
    match &blocks[2] {
        RichBlock::Table { headers, rows } => {
            assert_eq!(headers.len(), 2);
            assert_eq!(spans_to_plain(&headers[0]), "Service");
            assert_eq!(spans_to_plain(&headers[1]), "Status");
            assert_eq!(rows.len(), 2);
            assert_eq!(spans_to_plain(&rows[0][0]), "Mail");
            assert_eq!(spans_to_plain(&rows[0][1]), "Healthy");
            assert_eq!(spans_to_plain(&rows[1][0]), "Calendar");
            assert_eq!(spans_to_plain(&rows[1][1]), "Degraded");
        }
        other => panic!("expected RichBlock::Table, got {other:?}"),
    }
    assert_eq!(blocks.len(), 3);
}

#[test]
fn folds_outlook_gmail_and_plain_quoted_history() {
    let outlook_html = r#"
        <div><p>Sounds good, let's ship it.</p></div>
        <div id="appendonsend"></div>
        <hr tabindex="-1">
        <div id="divRplyFwdMsg">
            <b>From:</b> Alice &lt;alice@example.com&gt;<br>
            <b>Sent:</b> Monday, Nov 18, 2026<br>
        </div>
        <div><p>Can we release today?</p><p>Thanks, Alice</p></div>
    "#;
    let blocks = parse_message_blocks(outlook_html, &[]);
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks_to_plain(&blocks[..1]), "Sounds good, let's ship it.");
    match &blocks[1] {
        RichBlock::QuotedHistory { line_count, blocks } => {
            assert!(*line_count >= 3);
            let qplain = blocks_to_plain(blocks);
            assert!(qplain.contains("From: Alice"));
            assert!(qplain.contains("Can we release today?"));
        }
        other => panic!("expected QuotedHistory, got {other:?}"),
    }

    let gmail_html = r#"
        <div dir="ltr">I will review this afternoon.</div>
        <div class="gmail_quote">
            <div class="gmail_attr">On Mon, Nov 18, 2026 Alice wrote:</div>
            <blockquote class="gmail_quote">Please check PR #42.</blockquote>
        </div>
    "#;
    let gblocks = parse_message_blocks(gmail_html, &[]);
    assert_eq!(gblocks.len(), 2);
    assert!(matches!(gblocks[0], RichBlock::Paragraph(_)));
    assert!(matches!(gblocks[1], RichBlock::QuotedHistory { .. }));

    let plain_reply = "Yes, approved!\n\nOn Mon, Alice wrote:\n> Line one\n> Line two";
    let pblocks = parse_message_blocks(plain_reply, &[]);
    assert_eq!(pblocks.len(), 2);
    assert!(matches!(pblocks[0], RichBlock::Paragraph(_)));
    match &pblocks[1] {
        RichBlock::QuotedHistory { line_count, .. } => {
            assert!(*line_count >= 2);
        }
        other => panic!("expected QuotedHistory, got {other:?}"),
    }
}

#[test]
fn unwraps_quoted_history_when_no_visible_body_precedes_it() {
    let fwd_div_only = r#"
        <div id="divRplyFwdMsg">
            <b>From:</b> Alice &lt;alice@example.com&gt;<br>
            <b>Sent:</b> Monday, Nov 18, 2026<br>
        </div>
        <div><p>Forwarded corporate message body</p></div>
    "#;
    let blocks = parse_message_blocks(fwd_div_only, &[]);
    assert!(
        !blocks
            .iter()
            .any(|b| matches!(b, RichBlock::QuotedHistory { .. })),
        "expected sole QuotedHistory to unwrap, got {blocks:?}"
    );
    let plain = blocks_to_plain(&blocks);
    assert!(plain.contains("From: Alice"));
    assert!(plain.contains("Forwarded corporate message body"));

    let ko_fwd = r#"
        <hr tabindex="-1">
        <p>보낸 사람: 김철수<br>보낸 날짜: 2026-11-18<br>제목: 공유 드립니다</p>
        <p>본문 내용이 숨겨지면 안 됩니다.</p>
    "#;
    let ko_blocks = parse_message_blocks(ko_fwd, &[]);
    assert!(
        !ko_blocks
            .iter()
            .any(|b| matches!(b, RichBlock::QuotedHistory { .. })),
        "expected Korean forwarded body not to collapse into QuotedHistory: {ko_blocks:?}"
    );
    let ko_plain = blocks_to_plain(&ko_blocks);
    assert!(ko_plain.contains("보낸 사람: 김철수"));
    assert!(ko_plain.contains("본문 내용이 숨겨지면 안 됩니다."));

    let gmail_only =
        r#"<blockquote class="gmail_quote"><p>Entire reply wrapped in blockquote</p></blockquote>"#;
    let gblocks = parse_message_blocks(gmail_only, &[]);
    assert!(
        !gblocks
            .iter()
            .any(|b| matches!(b, RichBlock::QuotedHistory { .. })),
        "expected blockquote-only body to be visible: {gblocks:?}"
    );
    assert!(blocks_to_plain(&gblocks).contains("Entire reply wrapped in blockquote"));
}

#[test]
fn deeply_nested_corporate_layout_tables_preserve_all_text() {
    let html = r#"
        <table width="100%">
            <tr><td>
                <table width="600">
                    <tr>
                        <td width="20"> </td>
                        <td>
                            <div><h3>Notice</h3></div>
                            <table>
                                <tr><td>
                                    <p>Deeply nested corporate content</p>
                                </td></tr>
                            </table>
                        </td>
                    </tr>
                </table>
            </td></tr>
        </table>
    "#;
    let blocks = parse_message_blocks(html, &[]);
    let plain = blocks_to_plain(&blocks);
    assert!(plain.contains("Notice"));
    assert!(plain.contains("Deeply nested corporate content"));
}

#[test]
fn strips_inline_svg_canvas_style_and_display_none_without_leaking_noise() {
    let html = r#"
        <style>@media (max-width: 600px) { .banner { color: red; } } .x { display: none; }</style>
        <div style="display:none">hidden-preheader-secret</div>
        <p>Visible top text</p>
        <svg width="100" height="50">
            <desc>secret</desc>
            <title>svg-hidden-title</title>
            <rect width="10" height="10"/>
            <path d="M0 0 L10 10"/>
        </svg>
        <canvas width="200" height="100">canvas-fallback-noise</canvas>
        <blockquote>
            <style>.q { font-size: 12px; }</style>
            <span style="display:none">hidden-in-quote</span>
            <svg><desc>quote-svg-secret</desc><rect width="5" height="5"/></svg>
            <p>Quoted visible sentence</p>
        </blockquote>
        <p>Visible bottom text</p>
    "#;

    let blocks = parse_message_blocks(html, &[]);
    let plain = blocks_to_plain(&blocks);
    let md = blocks_to_markdown(&blocks);

    for out in [&plain, &md] {
        assert!(out.contains("Visible top text"), "missing top text: {out}");
        assert!(
            out.contains("Visible bottom text"),
            "missing bottom text: {out}"
        );
        assert!(
            out.contains("Quoted visible sentence"),
            "missing quoted text: {out}"
        );
        for leaked in [
            "secret",
            "svg-hidden-title",
            "quote-svg-secret",
            "canvas-fallback-noise",
            "hidden-preheader-secret",
            "hidden-in-quote",
            "color: red",
            "@media",
            "font-size",
            "<svg",
            "<rect",
            "<path",
        ] {
            assert!(
                !out.contains(leaked),
                "HTML parser leaked raw SVG/CSS/hidden noise `{leaked}` into output:\n{out}"
            );
        }
    }
}

#[test]
fn plain_text_mail_preserves_newlines_and_md() {
    let plain_md = "# Release Notes\n\nLine 1\nLine 2\n\n- **Item** with `code` and [link](https://example.com)\n- *Second* item\n\n> Quoted **important** note";
    let blocks = parse_message_blocks(plain_md, &[]);

    assert!(
        matches!(&blocks[0], RichBlock::Heading { level: 1, spans } if spans_to_plain(spans) == "Release Notes"),
        "expected H1 heading, got: {blocks:?}"
    );
    match &blocks[1] {
        RichBlock::Paragraph(spans) => {
            assert_eq!(spans_to_plain(spans), "Line 1\nLine 2");
        }
        other => panic!("expected Paragraph preserving newline, got: {other:?}"),
    }
    match &blocks[2] {
        RichBlock::BulletList(items) => {
            assert_eq!(items.len(), 2);
            assert!(
                items[0].iter().any(|s| s.text == "Item" && s.style.bold),
                "expected bold span for **Item**, got: {:?}",
                items[0]
            );
            assert!(
                items[0].iter().any(|s| s.text == "code" && s.style.code),
                "expected inline code span, got: {:?}",
                items[0]
            );
            assert!(
                items[0].iter().any(|s| s.text == "link"
                    && s.style.link_url.as_deref() == Some("https://example.com")),
                "expected link span, got: {:?}",
                items[0]
            );
            assert!(
                items[1]
                    .iter()
                    .any(|s| s.text == "Second" && s.style.italic),
                "expected italic span for *Second*, got: {:?}",
                items[1]
            );
        }
        other => panic!("expected BulletList, got: {other:?}"),
    }

    let plain_out = blocks_to_plain(&blocks);
    assert!(
        !plain_out.contains("**"),
        "raw markdown asterisks must not leak into plain output:\n{plain_out}"
    );
    assert!(plain_out.contains("Line 1\nLine 2"));

    let short_blocks = parse_message_blocks("Line 1\n\n- **Item**", &[]);
    assert_eq!(short_blocks.len(), 2, "got: {short_blocks:?}");
    assert!(matches!(&short_blocks[0], RichBlock::Paragraph(s) if spans_to_plain(s) == "Line 1"));
    match &short_blocks[1] {
        RichBlock::BulletList(items) => {
            assert_eq!(items.len(), 1);
            assert!(items[0].iter().any(|s| s.text == "Item" && s.style.bold));
        }
        other => panic!("expected BulletList, got: {other:?}"),
    }
    assert_eq!(blocks_to_plain(&short_blocks), "Line 1\n- Item");
}
