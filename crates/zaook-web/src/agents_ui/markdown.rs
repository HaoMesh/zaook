//! Shared TextView Markdown rendering for untrusted AI replies in chat surfaces.

use nsh_base::{MarkdownOptions, TextViewCodeAction, TextViewLinks, text_view};
use nsh_core::{prelude::*, t};

/// Keep model output passive: no remote images, parsed HTML, formulas that
/// load a web typesetter, or links that can act when pressed.
pub(crate) const CHAT_MARKDOWN_OPTIONS: MarkdownOptions = MarkdownOptions {
    math: false,
    html: false,
    alerts: true,
    links: false,
    images: false,
    frontmatter: false,
    mdx: false,
    preserve_line_breaks: true,
    streaming: false,
};

pub(crate) fn chat_markdown(markdown: Memo<Option<SharedString>>) -> View {
    view().w_full().min_w(px(0.0)).child(
        text_view()
            .w_full()
            .min_w(px(0.0))
            .markdown(markdown)
            .options(CHAT_MARKDOWN_OPTIONS)
            .links(TextViewLinks::Report)
            .selectable(true)
            .code_block_actions(vec![
                TextViewCodeAction::new("copy").with_label(t!("ns_chat_copy_code")),
            ])
            .into_element(),
    )
}

#[cfg(test)]
mod tests {
    use nsh_base::text_view::{Block, Document, Inline, Parser};

    use super::*;

    fn parse(source: &str) -> Document {
        Parser::new()
            .options(CHAT_MARKDOWN_OPTIONS)
            .markdown(source)
    }

    fn inline_has(inline: &Inline, pred: &impl Fn(&Inline) -> bool) -> bool {
        if pred(inline) {
            return true;
        }
        let children = match inline {
            Inline::Strong { content }
            | Inline::Emphasis { content }
            | Inline::Strikethrough { content }
            | Inline::Underline { content }
            | Inline::Highlight { content, .. }
            | Inline::SearchMatch { content, .. }
            | Inline::TextStyle { content, .. }
            | Inline::Superscript { content }
            | Inline::Subscript { content }
            | Inline::Small { content }
            | Inline::Link { content, .. } => Some(content.as_slice()),
            _ => None,
        };
        children.is_some_and(|children| children.iter().any(|child| inline_has(child, pred)))
    }

    fn blocks_have_inline(blocks: &[Block], pred: &impl Fn(&Inline) -> bool) -> bool {
        blocks.iter().any(|block| match block {
            Block::Paragraph { content, .. } | Block::Heading { content, .. } => {
                content.iter().any(|inline| inline_has(inline, pred))
            }
            Block::Blockquote { children, .. } | Block::Details { children, .. } => {
                blocks_have_inline(children, pred)
            }
            Block::List { items, .. } => items
                .iter()
                .any(|item| blocks_have_inline(&item.children, pred)),
            Block::Table(table) => table
                .head
                .iter()
                .chain(table.rows.iter().flatten())
                .any(|cell| cell.content.iter().any(|inline| inline_has(inline, pred))),
            _ => false,
        })
    }

    #[test]
    fn markdown_keeps_structure_and_code_blocks() {
        let doc = parse("# 标题\n\n**加粗** 与 `行内`\n\n```rust\nfn main() {}\n```");
        assert!(matches!(
            doc.blocks.first(),
            Some(Block::Heading { level: 1, .. })
        ));
        assert!(blocks_have_inline(&doc.blocks, &|inline| matches!(
            inline,
            Inline::Strong { .. }
        )));
        assert!(blocks_have_inline(&doc.blocks, &|inline| matches!(
            inline,
            Inline::Code { code } if code.as_str() == "行内"
        )));
        let code = doc
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::CodeBlock(code) => Some(code),
                _ => None,
            })
            .expect("code block");
        assert_eq!(code.language.as_deref(), Some("rust"));
        assert_eq!(code.code, "fn main() {}");
        assert!(!code.wrap);
    }

    #[test]
    fn untrusted_markdown_has_no_remote_or_active_content() {
        let source = concat!(
            "![追踪像素](https://evil.example/pixel.png)\n\n",
            "[点我](https://evil.example/go) 与 https://evil.example/bare\n\n",
            "<img src=\"https://evil.example/html.png\" onerror=\"alert(1)\">\n\n",
            "<script>alert(1)</script>\n\n",
            "$x^2$\n",
        );
        let doc = parse(source);
        assert!(!blocks_have_inline(&doc.blocks, &|inline| matches!(
            inline,
            Inline::Link { .. } | Inline::Image(_) | Inline::Math { .. } | Inline::Custom(_)
        )));
        assert!(
            !doc.blocks
                .iter()
                .any(|block| matches!(block, Block::Math { .. } | Block::Custom(_)))
        );
        let text = doc.plain_text();
        assert!(text.contains("追踪像素"));
        assert!(!text.contains("pixel.png"));
        assert!(text.contains("点我"));
        assert!(!text.contains("evil.example/go"));
        assert!(text.contains("https://evil.example/bare"));
        assert!(text.contains("<img src=\"https://evil.example/html.png\""));
        assert!(text.contains("<script>alert(1)</script>"));
        assert!(text.contains("$x^2$"));
    }

    #[test]
    fn chat_markdown_preserves_single_line_breaks() {
        let doc = parse("第一行\n第二行\n\n第三段");
        assert_eq!(doc.plain_text(), "第一行\n第二行\n\n第三段");
    }
}
