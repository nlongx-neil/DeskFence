//! Markdown 预览：把 `.md` 正文按常见语法渲染成排版结果，而不是显示原始标记。
//!
//! 解析与绘制都在 UI 线程完成（预览数据此时已在内存里），只覆盖常用语法：
//! 标题、段落、粗体/斜体/删除线/行内代码、链接、围栏代码块、引用、有序/无序列表、
//! 分隔线与简单表格。刻意不引入 Markdown 渲染依赖，避免为快速预览增加体积。

use crate::ui::theme::Palette;

/// 一个块级元素。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    Code {
        code: String,
    },
    Quote(String),
    ListItem {
        marker: String,
        depth: usize,
        text: String,
    },
    Rule,
    Table {
        head: Vec<String>,
        rows: Vec<Vec<String>>,
    },
}

/// 行内片段样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineStyle {
    Plain,
    Bold,
    Italic,
    Code,
    Strike,
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InlineSpan {
    text: String,
    style: InlineStyle,
}

/// 在主面板正文区绘制 Markdown，超长时在 `max_height` 内滚动。
///
/// 返回内容的自然高度（逻辑点）：调用方据此把窗口收缩到贴合内容。
pub fn draw(ui: &mut egui::Ui, text: &str, k: f32, pal: &Palette, max_height: f32) -> f32 {
    let blocks = parse_blocks(text);
    let out = egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(max_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (idx, block) in blocks.iter().enumerate() {
                if idx > 0 {
                    ui.add_space(6.0 * k);
                }
                draw_block(ui, idx, block, k, pal);
            }
        });
    out.content_size.y
}

fn draw_block(ui: &mut egui::Ui, idx: usize, block: &Block, k: f32, pal: &Palette) {
    let width = ui.available_width();
    match block {
        Block::Heading { level, text } => {
            let size = match level {
                1 => 20.0,
                2 => 17.5,
                3 => 15.5,
                4 => 14.0,
                5 => 13.0,
                _ => 12.5,
            } * k;
            if *level <= 2 {
                ui.add_space(2.0 * k);
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(text)
                        .size(size)
                        .family(bold_family())
                        .color(pal.text),
                )
                .wrap(),
            );
        }
        Block::Paragraph(text) => {
            let job = inline_job(&parse_inline(text), 12.5 * k, pal, width);
            ui.add(egui::Label::new(job).wrap());
        }
        Block::Code { code } => {
            egui::Frame::new()
                .fill(pal.card_bg)
                .corner_radius(egui::CornerRadius::same(6))
                .inner_margin(egui::Margin {
                    left: 8,
                    right: 8,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        egui::RichText::new(code.trim_end())
                            .monospace()
                            .size(11.5 * k)
                            .color(pal.text),
                    );
                });
        }
        Block::Quote(text) => {
            let inner = egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 10,
                    right: 4,
                    top: 2,
                    bottom: 2,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let job = inline_job(
                        &parse_inline(&text.replace('\n', " ")),
                        12.0 * k,
                        pal,
                        ui.available_width(),
                    );
                    ui.add(egui::Label::new(job).wrap());
                });
            let r = inner.response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(r.left_top(), egui::vec2(3.0 * k, r.height())),
                egui::CornerRadius::same(1),
                pal.border,
            );
        }
        Block::ListItem {
            marker,
            depth,
            text,
        } => {
            let mut spans = Vec::new();
            let indent = "    ".repeat(*depth);
            spans.push(InlineSpan {
                text: format!("{indent}{marker} "),
                style: InlineStyle::Plain,
            });
            spans.extend(parse_inline(text));
            let mut job = inline_job(&spans, 12.5 * k, pal, width);
            // 列表符号用弱化色，正文保持正常前景。
            if let Some(first) = job.sections.first_mut() {
                first.format.color = pal.text_dim;
            }
            ui.add(egui::Label::new(job).wrap());
        }
        Block::Rule => {
            ui.add_space(2.0 * k);
            ui.separator();
            ui.add_space(2.0 * k);
        }
        Block::Table { head, rows } => {
            egui::Grid::new(("md-table", idx))
                .striped(true)
                .num_columns(head.len().max(1))
                .spacing([10.0 * k, 4.0 * k])
                .show(ui, |ui| {
                    for cell in head {
                        ui.label(
                            egui::RichText::new(cell)
                                .size(12.0 * k)
                                .family(bold_family())
                                .color(pal.text),
                        );
                    }
                    ui.end_row();
                    for row in rows {
                        for col in 0..head.len() {
                            let cell = row.get(col).map(String::as_str).unwrap_or("");
                            ui.label(egui::RichText::new(cell).size(12.0 * k).color(pal.text));
                        }
                        ui.end_row();
                    }
                });
        }
    }
}

fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name("zh_bold".into())
}

/// 生成带行内样式的排版任务。
fn inline_job(
    spans: &[InlineSpan],
    size: f32,
    pal: &Palette,
    wrap_width: f32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = wrap_width.max(32.0);
    for span in spans {
        let mut fmt = egui::TextFormat {
            font_id: egui::FontId::proportional(size),
            color: pal.text,
            ..Default::default()
        };
        match span.style {
            InlineStyle::Plain => {}
            InlineStyle::Bold => fmt.font_id = egui::FontId::new(size, bold_family()),
            InlineStyle::Italic => fmt.italics = true,
            InlineStyle::Code => {
                fmt.font_id = egui::FontId::monospace((size - 1.0).max(8.0));
                fmt.background = pal.card_bg;
            }
            InlineStyle::Strike => fmt.strikethrough = egui::Stroke::new(1.0, pal.text),
            InlineStyle::Link => {
                fmt.color = pal.accent;
                fmt.underline = egui::Stroke::new(1.0, pal.accent);
            }
        }
        job.append(&span.text, 0.0, fmt);
    }
    job
}

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

fn parse_blocks(src: &str) -> Vec<Block> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        if let Some(marker) = fence_marker(trimmed) {
            i += 1;
            let mut code = String::new();
            while i < lines.len() && !lines[i].trim_start().starts_with(marker) {
                code.push_str(lines[i]);
                code.push('\n');
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            out.push(Block::Code { code });
            continue;
        }

        if let Some((level, text)) = heading(trimmed) {
            out.push(Block::Heading { level, text });
            i += 1;
            continue;
        }

        if is_rule(trimmed) {
            out.push(Block::Rule);
            i += 1;
            continue;
        }

        if trimmed.starts_with('>') {
            let mut buf: Vec<String> = Vec::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let l = lines[i].trim_start();
                let rest = l.strip_prefix('>').unwrap_or(l);
                buf.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                i += 1;
            }
            out.push(Block::Quote(buf.join("\n")));
            continue;
        }

        if trimmed.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1].trim()) {
            let head = split_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if t.is_empty() || !t.contains('|') {
                    break;
                }
                rows.push(split_row(t));
                i += 1;
            }
            out.push(Block::Table { head, rows });
            continue;
        }

        if let Some((depth, marker, text)) = list_item(raw) {
            out.push(Block::ListItem {
                marker,
                depth,
                text,
            });
            i += 1;
            continue;
        }

        let mut buf: Vec<String> = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty() || is_block_start(&lines, i) {
                break;
            }
            buf.push(t.to_string());
            i += 1;
        }
        if buf.is_empty() {
            // 兜底：任何未被识别的行都按普通段落消费，避免死循环。
            buf.push(trimmed.to_string());
            i += 1;
        }
        out.push(Block::Paragraph(buf.join(" ")));
    }
    out
}

fn is_block_start(lines: &[&str], i: usize) -> bool {
    let t = lines[i].trim();
    fence_marker(t).is_some()
        || heading(t).is_some()
        || is_rule(t)
        || t.starts_with('>')
        || list_item(lines[i]).is_some()
        || (t.contains('|') && i + 1 < lines.len() && is_table_sep(lines[i + 1].trim()))
}

fn fence_marker(trimmed: &str) -> Option<&'static str> {
    if trimmed.starts_with("```") {
        Some("```")
    } else if trimmed.starts_with("~~~") {
        Some("~~~")
    } else {
        None
    }
}

fn heading(trimmed: &str) -> Option<(u8, String)> {
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim();
    (!text.is_empty()).then(|| (hashes as u8, text.to_string()))
}

fn is_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = compact.chars().next().unwrap();
    matches!(first, '-' | '*' | '_') && compact.chars().all(|c| c == first)
}

fn is_table_sep(trimmed: &str) -> bool {
    if !trimmed.contains('-') {
        return false;
    }
    split_row(trimmed).iter().all(|cell| {
        let cell = cell.trim_matches(':');
        !cell.is_empty() && cell.chars().all(|c| c == '-')
    })
}

fn split_row(trimmed: &str) -> Vec<String> {
    trimmed
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

/// 解析列表项：返回（缩进层级，符号，正文）。
fn list_item(line: &str) -> Option<(usize, String, String)> {
    let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let depth = (indent / 2).min(6);
    let rest = line.trim_start();
    let (marker_len, mut marker) =
        if rest.starts_with("- ") || rest.starts_with("* ") || rest.starts_with("+ ") {
            (2, "•".to_string())
        } else {
            let digits = rest.chars().take_while(char::is_ascii_digit).count();
            if digits == 0 || digits > 3 {
                return None;
            }
            let after_digits = &rest[digits..];
            let punct = after_digits.chars().next()?;
            if !matches!(punct, '.' | ')') || !after_digits[punct.len_utf8()..].starts_with(' ') {
                return None;
            }
            (
                digits + punct.len_utf8() + 1,
                format!("{}.", &rest[..digits]),
            )
        };
    let text = &rest[marker_len..];
    // 任务列表：把 "[ ]"/"[x]" 提升为列表符号。
    let mut text = text.to_string();
    if let Some(rest) = text.strip_prefix("[ ] ") {
        marker = "[ ]".to_string();
        text = rest.to_string();
    } else if let Some(rest) = text
        .strip_prefix("[x] ")
        .or_else(|| text.strip_prefix("[X] "))
    {
        marker = "[x]".to_string();
        text = rest.to_string();
    }
    Some((depth, marker, text))
}

/// 行内解析：代码/图片/链接/粗体/斜体/删除线/转义。
fn parse_inline(s: &str) -> Vec<InlineSpan> {
    let mut out: Vec<InlineSpan> = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;
    while i < s.len() {
        let rest = &s[i..];

        if let Some(after) = rest.strip_prefix('`') {
            if let Some(rel) = after.find('`') {
                push_plain(&mut out, &mut buf);
                out.push(InlineSpan {
                    text: after[..rel].to_string(),
                    style: InlineStyle::Code,
                });
                i += 1 + rel + 1;
                continue;
            }
        }

        if rest.starts_with("![") {
            if let Some((alt, used)) = link_like(&rest[1..]) {
                push_plain(&mut out, &mut buf);
                out.push(InlineSpan {
                    text: crate::i18n::trf("[图片：{}]", &[&alt]),
                    style: InlineStyle::Plain,
                });
                i += 1 + used;
                continue;
            }
        }

        if rest.starts_with('[') {
            if let Some((text, used)) = link_like(rest) {
                push_plain(&mut out, &mut buf);
                out.push(InlineSpan {
                    text,
                    style: InlineStyle::Link,
                });
                i += used;
                continue;
            }
        }

        let mut matched = false;
        for (marker, style) in [
            ("**", InlineStyle::Bold),
            ("__", InlineStyle::Bold),
            ("~~", InlineStyle::Strike),
            ("*", InlineStyle::Italic),
            ("_", InlineStyle::Italic),
        ] {
            if let Some(after) = rest.strip_prefix(marker) {
                if let Some(rel) = after.find(marker) {
                    let inner = &after[..rel];
                    // 强调符号内侧紧贴空白时不成立（例如 "a * b * c"），按原样保留。
                    if !inner.starts_with(char::is_whitespace)
                        && !inner.ends_with(char::is_whitespace)
                    {
                        push_plain(&mut out, &mut buf);
                        out.push(InlineSpan {
                            text: inner.to_string(),
                            style,
                        });
                        i += marker.len() + rel + marker.len();
                        matched = true;
                        break;
                    }
                }
            }
        }
        if matched {
            continue;
        }

        if let Some(after) = rest.strip_prefix('\\') {
            if let Some(c) = after.chars().next() {
                buf.push(c);
                i += 1 + c.len_utf8();
                continue;
            }
        }

        let c = rest.chars().next().unwrap();
        buf.push(c);
        i += c.len_utf8();
    }
    push_plain(&mut out, &mut buf);
    out
}

fn push_plain(out: &mut Vec<InlineSpan>, buf: &mut String) {
    if !buf.is_empty() {
        out.push(InlineSpan {
            text: std::mem::take(buf),
            style: InlineStyle::Plain,
        });
    }
}

/// 解析 `[文本](地址)`，返回（文本，消耗的字节数）。
fn link_like(s: &str) -> Option<(String, usize)> {
    let close = s.find("](")?;
    if close == 0 {
        return None;
    }
    let text = &s[1..close];
    let after = &s[close + 2..];
    let end = after.find(')')?;
    Some((text.to_string(), close + 2 + end + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_blocks() {
        let src = "# 标题\n\n普通**加粗**段落\n\n- 项目一\n  - 子项\n1. 编号\n\n> 引用\n\n```rust\nfn a() {}\n```\n\n---\n\n| 名 | 值 |\n| --- | --- |\n| a | 1 |\n";
        let blocks = parse_blocks(src);
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 1,
                text: "标题".into()
            }
        );
        assert!(blocks.contains(&Block::Paragraph("普通**加粗**段落".into())));
        assert!(blocks.contains(&Block::ListItem {
            marker: "•".into(),
            depth: 0,
            text: "项目一".into()
        }));
        assert!(blocks.contains(&Block::ListItem {
            marker: "•".into(),
            depth: 1,
            text: "子项".into()
        }));
        assert!(blocks.contains(&Block::ListItem {
            marker: "1.".into(),
            depth: 0,
            text: "编号".into()
        }));
        assert!(blocks.contains(&Block::Quote("引用".into())));
        assert!(blocks.contains(&Block::Code {
            code: "fn a() {}\n".into()
        }));
        assert!(blocks.contains(&Block::Rule));
        assert!(blocks.contains(&Block::Table {
            head: vec!["名".into(), "值".into()],
            rows: vec![vec!["a".into(), "1".into()]],
        }));
    }

    #[test]
    fn parses_inline_styles() {
        let spans = parse_inline("a **b** *c* `d` ~~e~~ [f](http://x) ![g](y.png)");
        let styles: Vec<InlineStyle> = spans.iter().map(|s| s.style).collect();
        assert!(styles.contains(&InlineStyle::Bold));
        assert!(styles.contains(&InlineStyle::Italic));
        assert!(styles.contains(&InlineStyle::Code));
        assert!(styles.contains(&InlineStyle::Strike));
        assert!(styles.contains(&InlineStyle::Link));
        assert!(spans.iter().any(|s| s.text == "[图片：g]"));
    }

    #[test]
    fn unmatched_markers_stay_literal() {
        let spans = parse_inline("a * b * c");
        let plain: String = spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(plain, "a * b * c");
    }

    #[test]
    fn renders_headless_without_panic() {
        let ctx = egui::Context::default();
        crate::ui::theme::apply(&ctx, true);
        let pal = crate::ui::theme::palette(true);
        let doc = "# 标题\n\n段落 **粗体** *斜体* `code` [链接](https://example.com)\n\n\
                   - 列表\n\n```\ncode\n```\n\n> 引用\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            draw(ui, doc, 1.0, &pal, 300.0);
        });
        // 无渲染后端：显式丢弃字体纹理增量，避免 epaint 在 Drop 时 panic。
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty(), "Markdown 预览应产生绘制输出");
    }

    #[test]
    fn task_list_marker_is_extracted() {
        let blocks = parse_blocks("- [x] 完成\n- [ ] 待办\n");
        assert_eq!(
            blocks[0],
            Block::ListItem {
                marker: "[x]".into(),
                depth: 0,
                text: "完成".into()
            }
        );
        assert_eq!(
            blocks[1],
            Block::ListItem {
                marker: "[ ]".into(),
                depth: 0,
                text: "待办".into()
            }
        );
    }
}
