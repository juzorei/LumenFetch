use ego_tree::NodeRef;
use scraper::node::Node;
use scraper::{Html, Selector};
use serde::Serialize;
use url::Url;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Link {
    pub text: String,
    pub href: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Extracted {
    pub title: Option<String>,
    pub description: Option<String>,
    pub canonical: Option<String>,
    pub lang: Option<String>,
    pub markdown: String,
    pub text: String,
    pub links: Vec<Link>,
    pub headings: Vec<Heading>,
    pub word_count: usize,
}

pub fn extract(html: &str, base_url: &str) -> Extracted {
    let document = Html::parse_document(html);
    let base = Url::parse(base_url).ok();

    let title = select_first_text(&document, "title").or_else(|| {
        ["h1", "h2"]
            .iter()
            .find_map(|selector| select_first_text(&document, selector))
    });
    let description = select_meta_content(&document, "meta[name=\"description\"]");
    let canonical = select_attr(&document, "link[rel=\"canonical\"]", "href");
    let lang = select_attr(&document, "html", "lang");

    let links = extract_links(&document, base.as_ref());
    let headings = extract_headings(&document);

    let body = document
        .select(&Selector::parse("body").expect("valid selector"))
        .next();
    let mut markdown = String::new();
    if let Some(body) = body {
        render_children(body.children(), &mut markdown, base.as_ref());
    } else {
        render_children(
            document.tree.root().children(),
            &mut markdown,
            base.as_ref(),
        );
    }
    let markdown = cleanup_markdown(&markdown);

    let text = body
        .map(|body| {
            let mut raw = String::new();
            collect_visible_text(*body, &mut raw);
            collapse_whitespace(&raw).trim().to_string()
        })
        .unwrap_or_default();
    let word_count = text.split_whitespace().count();

    Extracted {
        title,
        description,
        canonical,
        lang,
        markdown,
        text,
        links,
        headings,
        word_count,
    }
}

fn select_first_text(document: &Html, selector: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
        .trim()
        .to_string();
    (!text.is_empty()).then_some(text)
}

fn select_meta_content(document: &Html, selector: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let content = element.value().attr("content")?;
    let content = collapse_whitespace(content).trim().to_string();
    (!content.is_empty()).then_some(content)
}

fn select_attr(document: &Html, selector: &str, attr: &str) -> Option<String> {
    let selector = Selector::parse(selector).ok()?;
    let element = document.select(&selector).next()?;
    let value = element.value().attr(attr)?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn extract_links(document: &Html, base: Option<&Url>) -> Vec<Link> {
    let selector = Selector::parse("a[href]").expect("valid selector");
    let mut links = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for element in document.select(&selector) {
        let raw_href = element.value().attr("href").unwrap_or_default().trim();
        if raw_href.is_empty()
            || raw_href.starts_with('#')
            || raw_href.to_ascii_lowercase().starts_with("javascript:")
        {
            continue;
        }
        let href = resolve_url(base, raw_href);
        let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
            .trim()
            .to_string();
        if seen.insert(href.clone()) {
            links.push(Link { text, href });
        }
    }
    links
}

fn extract_headings(document: &Html) -> Vec<Heading> {
    let selector = Selector::parse("h1, h2, h3, h4, h5, h6").expect("valid selector");
    document
        .select(&selector)
        .filter_map(|element| {
            let level = element
                .value()
                .name()
                .strip_prefix('h')?
                .parse::<u8>()
                .ok()?;
            let text = collapse_whitespace(&element.text().collect::<Vec<_>>().join(" "))
                .trim()
                .to_string();
            (!text.is_empty()).then_some(Heading { level, text })
        })
        .collect()
}

fn resolve_url(base: Option<&Url>, raw: &str) -> String {
    if let Some(base) = base {
        if let Ok(joined) = base.join(raw) {
            return joined.to_string();
        }
    }
    raw.to_string()
}

fn render_children(
    children: ego_tree::iter::Children<'_, Node>,
    out: &mut String,
    base: Option<&Url>,
) {
    for child in children {
        render_node(child, out, base);
    }
}

fn render_node(node: NodeRef<'_, Node>, out: &mut String, base: Option<&Url>) {
    match node.value() {
        Node::Text(text) => out.push_str(&collapse_whitespace(text)),
        Node::Element(element) => {
            let tag = element.name();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "canvas"
            ) {
                return;
            }
            match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag.trim_start_matches('h').parse::<usize>().unwrap_or(1);
                    ensure_blank_line(out);
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                    render_children(node.children(), out, base);
                    out.push('\n');
                }
                "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "aside"
                | "figure" | "figcaption" | "table" | "thead" | "tbody" | "tr" => {
                    ensure_newline(out);
                    render_children(node.children(), out, base);
                    ensure_newline(out);
                }
                "ul" | "ol" => {
                    ensure_newline(out);
                    let ordered = tag == "ol";
                    let mut index = 0usize;
                    for child in node.children() {
                        if let Some(element) = child.value().as_element() {
                            if element.name() != "li" {
                                continue;
                            }
                            index += 1;
                            ensure_newline(out);
                            if ordered {
                                out.push_str(&format!("{index}. "));
                            } else {
                                out.push_str("- ");
                            }
                            render_children(child.children(), out, base);
                            out.push('\n');
                        }
                    }
                    ensure_newline(out);
                }
                "li" => {
                    ensure_newline(out);
                    out.push_str("- ");
                    render_children(node.children(), out, base);
                    out.push('\n');
                }
                "blockquote" => {
                    let mut inner = String::new();
                    render_children(node.children(), &mut inner, base);
                    ensure_blank_line(out);
                    for line in inner.trim().lines() {
                        out.push_str("> ");
                        out.push_str(line);
                        out.push('\n');
                    }
                }
                "pre" => {
                    ensure_blank_line(out);
                    let code = collect_text(node);
                    out.push_str("```\n");
                    out.push_str(code.trim_matches('\n'));
                    out.push_str("\n```\n");
                }
                "code" => {
                    out.push('`');
                    render_children(node.children(), out, base);
                    out.push('`');
                }
                "strong" | "b" => {
                    out.push_str("**");
                    render_children(node.children(), out, base);
                    out.push_str("**");
                }
                "em" | "i" => {
                    out.push('*');
                    render_children(node.children(), out, base);
                    out.push('*');
                }
                "a" => {
                    let href = element
                        .attr("href")
                        .map(|value| resolve_url(base, value.trim()));
                    if let Some(href) =
                        href.filter(|href| !href.is_empty() && !href.starts_with("javascript:"))
                    {
                        out.push('[');
                        render_children(node.children(), out, base);
                        out.push_str("](");
                        out.push_str(&href);
                        out.push(')');
                    } else {
                        render_children(node.children(), out, base);
                    }
                }
                "img" => {
                    let src = element
                        .attr("src")
                        .map(|value| resolve_url(base, value.trim()));
                    let alt = element.attr("alt").unwrap_or("");
                    if let Some(src) = src.filter(|src| !src.is_empty()) {
                        out.push_str(&format!("![{}]({src})", alt.replace(']', "\\]")));
                    }
                }
                "br" => out.push('\n'),
                _ => render_children(node.children(), out, base),
            }
        }
        _ => {}
    }
}

fn collect_text(node: NodeRef<'_, Node>) -> String {
    match node.value() {
        Node::Text(text) => text.to_string(),
        Node::Element(_) => node.children().map(collect_text).collect(),
        _ => String::new(),
    }
}

fn collect_visible_text(node: NodeRef<'_, Node>, out: &mut String) {
    match node.value() {
        Node::Text(text) => out.push_str(text),
        Node::Element(element) => {
            let tag = element.name();
            if matches!(
                tag,
                "script" | "style" | "noscript" | "svg" | "iframe" | "template" | "canvas"
            ) {
                return;
            }
            let block = matches!(
                tag,
                "p" | "div"
                    | "section"
                    | "article"
                    | "main"
                    | "header"
                    | "footer"
                    | "aside"
                    | "li"
                    | "tr"
                    | "td"
                    | "th"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "br"
            );
            if block {
                out.push(' ');
            }
            for child in node.children() {
                collect_visible_text(child, out);
            }
            if block {
                out.push(' ');
            }
        }
        _ => {}
    }
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.ends_with("\n\n") {
            out.push('\n');
        }
    }
}

fn collapse_whitespace(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

fn cleanup_markdown(markdown: &str) -> String {
    let mut lines: Vec<String> = markdown
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let mut out = String::new();
    let mut blank_run = 0;
    for line in lines {
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTML: &str = r#"
        <!doctype html>
        <html lang="en">
        <head>
            <title>  Example   Page </title>
            <meta name="description" content="A test page">
            <link rel="canonical" href="/canonical">
        </head>
        <body>
            <nav><a href="/nav">Navigation</a></nav>
            <main>
                <h1>Welcome</h1>
                <p>Hello <strong>world</strong> and <a href="/docs?x=1">docs</a>.</p>
                <ul><li>First</li><li>Second</li></ul>
                <pre>fn main() {}</pre>
                <script>alert('x')</script>
                <img src="/img.png" alt="Logo">
            </main>
        </body>
        </html>
    "#;

    #[test]
    fn extracts_metadata_text_and_links() {
        let extracted = extract(HTML, "https://example.test/page");
        assert_eq!(extracted.title.as_deref(), Some("Example Page"));
        assert_eq!(extracted.description.as_deref(), Some("A test page"));
        assert_eq!(extracted.lang.as_deref(), Some("en"));
        assert_eq!(extracted.canonical.as_deref(), Some("/canonical"));
        assert_eq!(extracted.links.len(), 2);
        assert_eq!(extracted.links[1].href, "https://example.test/docs?x=1");
        assert_eq!(extracted.headings[0].level, 1);
        assert_eq!(extracted.headings[0].text, "Welcome");
        assert!(extracted.text.contains("Hello world and docs."));
        assert!(!extracted.text.contains("alert"));
        assert!(extracted.markdown.contains("# Welcome"));
        assert!(extracted
            .markdown
            .contains("[docs](https://example.test/docs?x=1)"));
        assert!(extracted.markdown.contains("**world**"));
        assert!(extracted.markdown.contains("- First"));
        assert!(extracted.markdown.contains("```"));
        assert!(extracted
            .markdown
            .contains("![Logo](https://example.test/img.png)"));
        assert!(!extracted.markdown.contains("alert"));
    }

    #[test]
    fn handles_empty_or_minimal_html() {
        let extracted = extract(
            "<html><body><p>Only text</p></body></html>",
            "https://x.test",
        );
        assert_eq!(extracted.text, "Only text");
        assert_eq!(extracted.word_count, 2);
        assert!(extracted.title.is_none());
        assert!(extracted.links.is_empty());
    }

    #[test]
    fn collapses_whitespace() {
        assert_eq!(collapse_whitespace("a   b\n\tc "), "a b c ");
    }
}
