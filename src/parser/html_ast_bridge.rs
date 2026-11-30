//! Conversions between [`bitefoundry_html::rich_ast`] blocks/spans and
//! Outlook's [`RichBlock`] / [`RichSpan`] models.

use bitefoundry_html::rich_ast::{
    RichBlock as AstBlock, RichListItem, RichSpan as AstSpan, RichTable as AstTable,
    TextStyleFlags as AstStyle,
};

use super::{OutlookAstBlock, OutlookCustom};
use crate::models::{RichBlock, RichSpan, TextStyleFlags};

fn ast_span_to_model(span: &AstSpan) -> RichSpan {
    RichSpan {
        text: span.text.clone(),
        style: TextStyleFlags {
            bold: span.style.is_bold(),
            italic: span.style.is_italic(),
            strike: span.style.is_strike(),
            underline: span.style.is_underline(),
            code: span.style.is_code(),
            mention: span.style.is_mention(),
            link_url: span.href.clone(),
        },
    }
}

fn model_span_to_ast(span: &RichSpan) -> AstSpan {
    let mut style = AstStyle::NONE;
    if span.style.bold {
        style |= AstStyle::BOLD;
    }
    if span.style.italic {
        style |= AstStyle::ITALIC;
    }
    if span.style.strike {
        style |= AstStyle::STRIKE;
    }
    if span.style.underline {
        style |= AstStyle::UNDERLINE;
    }
    if span.style.code {
        style |= AstStyle::CODE;
    }
    if span.style.mention {
        style |= AstStyle::MENTION;
    }
    AstSpan::styled(span.text.clone(), style, span.style.link_url.clone())
}

fn ast_list_items_to_model(
    items: &[RichListItem],
    ordered_start: Option<u64>,
) -> Vec<Vec<RichSpan>> {
    let mut next_num = ordered_start.unwrap_or(1);
    items
        .iter()
        .map(|item| {
            let mut spans = Vec::with_capacity(item.spans.len() + 2);
            let mut prefix = String::new();
            if item.depth > 0 {
                prefix.push_str(&"  ".repeat(item.depth as usize));
            }
            if ordered_start.is_some() && item.depth == 0 {
                prefix.push_str(&format!("{next_num}. "));
                next_num += 1;
            }
            if let Some(checked) = item.checked {
                prefix.push_str(if checked { "☑ " } else { "☐ " });
            }
            if !prefix.is_empty() {
                spans.push(RichSpan::plain(prefix));
            }
            spans.extend(item.spans.iter().map(ast_span_to_model));
            spans
        })
        .collect()
}

pub(super) fn ast_blocks_to_model(blocks: &[OutlookAstBlock]) -> Vec<RichBlock> {
    blocks
        .iter()
        .map(|block| match block {
            AstBlock::Paragraph(spans) => {
                RichBlock::Paragraph(spans.iter().map(ast_span_to_model).collect())
            }
            AstBlock::Heading { level, spans } => RichBlock::Heading {
                level: *level,
                spans: spans.iter().map(ast_span_to_model).collect(),
            },
            AstBlock::Quote(spans) => {
                RichBlock::Quote(spans.iter().map(ast_span_to_model).collect())
            }
            AstBlock::CodeBlock { lang, code } => RichBlock::CodeBlock {
                lang: lang.clone(),
                code: code.clone(),
            },
            AstBlock::BulletList(items) => {
                RichBlock::BulletList(ast_list_items_to_model(items, None))
            }
            AstBlock::OrderedList { start, items } => {
                RichBlock::BulletList(ast_list_items_to_model(items, Some(*start)))
            }
            AstBlock::Table(table) => RichBlock::Table {
                headers: table
                    .headers
                    .iter()
                    .map(|c| c.iter().map(ast_span_to_model).collect())
                    .collect(),
                rows: table
                    .rows
                    .iter()
                    .map(|r| {
                        r.iter()
                            .map(|c| c.iter().map(ast_span_to_model).collect())
                            .collect()
                    })
                    .collect(),
            },
            AstBlock::Divider => RichBlock::Divider,
            AstBlock::AttachmentChip { id, name } => RichBlock::AttachmentChip {
                id: id.clone(),
                name: name.clone(),
            },
            AstBlock::InlineImageChip {
                src,
                content_id,
                index,
            } => RichBlock::InlineImageChip {
                src: src.clone(),
                content_id: content_id.clone(),
                index: *index,
            },
            AstBlock::Custom(OutlookCustom::QuotedHistory { line_count, blocks }) => {
                RichBlock::QuotedHistory {
                    line_count: *line_count,
                    blocks: ast_blocks_to_model(blocks),
                }
            }
        })
        .collect()
}

pub(super) fn model_blocks_to_ast(blocks: &[RichBlock]) -> Vec<OutlookAstBlock> {
    blocks
        .iter()
        .map(|block| match block {
            RichBlock::Paragraph(spans) => {
                AstBlock::Paragraph(spans.iter().map(model_span_to_ast).collect())
            }
            RichBlock::Heading { level, spans } => AstBlock::Heading {
                level: *level,
                spans: spans.iter().map(model_span_to_ast).collect(),
            },
            RichBlock::Quote(spans) => {
                AstBlock::Quote(spans.iter().map(model_span_to_ast).collect())
            }
            RichBlock::CodeBlock { lang, code } => AstBlock::CodeBlock {
                lang: lang.clone(),
                code: code.clone(),
            },
            RichBlock::BulletList(items) => AstBlock::BulletList(
                items
                    .iter()
                    .map(|spans| RichListItem::new(spans.iter().map(model_span_to_ast).collect()))
                    .collect(),
            ),
            RichBlock::Table { headers, rows } => AstBlock::Table(AstTable {
                headers: headers
                    .iter()
                    .map(|c| c.iter().map(model_span_to_ast).collect())
                    .collect(),
                rows: rows
                    .iter()
                    .map(|r| {
                        r.iter()
                            .map(|c| c.iter().map(model_span_to_ast).collect())
                            .collect()
                    })
                    .collect(),
            }),
            RichBlock::Divider => AstBlock::Divider,
            RichBlock::AttachmentChip { id, name } => AstBlock::AttachmentChip {
                id: id.clone(),
                name: name.clone(),
            },
            RichBlock::InlineImageChip {
                src,
                content_id,
                index,
            } => AstBlock::InlineImageChip {
                src: src.clone(),
                content_id: content_id.clone(),
                index: *index,
            },
            RichBlock::QuotedHistory { line_count, blocks } => {
                AstBlock::Custom(OutlookCustom::QuotedHistory {
                    line_count: *line_count,
                    blocks: model_blocks_to_ast(blocks),
                })
            }
        })
        .collect()
}
