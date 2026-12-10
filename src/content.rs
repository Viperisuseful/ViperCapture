use crate::error::{RenderError, RenderResult};
use once_cell::sync::Lazy;
use pulldown_cmark::{Parser, html};
use regex::Regex;
use serde_json::{Value, json};
use url::Url;

pub const MARKDOWN_TEMPLATE: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>ViperCapture Markdown</title>
<style>
:root { color-scheme: light; }
body {
  box-sizing: border-box;
  margin: 0 auto;
  max-width: 860px;
  padding: 48px 32px;
  background: #ffffff;
  color: #1f2937;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  font-size: 16px;
  line-height: 1.65;
}
h1, h2, h3, h4, h5, h6 { color: #111827; line-height: 1.25; margin: 1.5em 0 0.5em; }
h1 { font-size: 2rem; border-bottom: 1px solid #e5e7eb; padding-bottom: 0.25em; }
h2 { font-size: 1.5rem; }
h3 { font-size: 1.25rem; }
p, ul, ol, blockquote, pre, table { margin: 0 0 1rem; }
a { color: #2563eb; }
blockquote { border-left: 4px solid #d1d5db; color: #4b5563; padding-left: 1rem; margin-left: 0; }
pre { background: #f3f4f6; border-radius: 8px; overflow-x: auto; padding: 1rem; }
code { background: #f3f4f6; border-radius: 4px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.92em; padding: 0.15em 0.3em; }
pre code { background: transparent; padding: 0; }
table { border-collapse: collapse; width: 100%; }
th, td { border: 1px solid #d1d5db; padding: 0.45rem 0.6rem; }
th { background: #f9fafb; }
img { max-width: 100%; }
</style>
</head>
<body>
__CONTENT__
</body>
</html>
"#;

pub fn markdown_to_html(source: &str) -> RenderResult<String> {
    if source.trim().is_empty() {
        return Err(RenderError::new(
            "raw_input_empty",
            "Markdown input is empty.",
            422,
            false,
        ));
    }
    let parser = Parser::new(source);
    let mut body = String::new();
    html::push_html(&mut body, parser);
    Ok(MARKDOWN_TEMPLATE.replace("__CONTENT__", &body))
}

pub fn normalize_html_source(source: &str) -> RenderResult<String> {
    if source.trim().is_empty() {
        return Err(RenderError::new(
            "raw_input_empty",
            "HTML input is empty.",
            422,
            false,
        ));
    }
    Ok(source.to_owned())
}

pub const SHADOW_SERIALIZE_SCRIPT: &str = r#"() => {
    const serialize = (node) => {
        if (node.nodeType === Node.TEXT_NODE) return node.nodeValue;
        if (node.nodeType !== Node.ELEMENT_NODE) return '';
        const tag = node.tagName.toLowerCase();
        if (tag === 'script' || tag === 'style') {
            return node.outerHTML;
        }
        const attrs = Array.from(node.attributes).map((attr) => {
            const value = attr.value.replace(/&/g, '&amp;').replace(/"/g, '&quot;');
            return ` ${attr.name}="${value}"`;
        }).join('');
        let inner = '';
        for (const child of node.childNodes) inner += serialize(child);
        if (node.shadowRoot) {
            for (const child of node.shadowRoot.childNodes) inner += serialize(child);
        }
        const voidTags = new Set(['area','base','br','col','embed','hr','img','input','link','meta','param','source','track','wbr']);
        if (voidTags.has(tag)) return `<${tag}${attrs}>`;
        return `<${tag}${attrs}>${inner}</${tag}>`;
    };
    const doctype = document.doctype ? `<!DOCTYPE ${document.doctype.name}>` : '<!DOCTYPE html>';
    return `${doctype}\n${serialize(document.documentElement)}`;
}"#;

pub const METADATA_SCRIPT: &str = r#"(selectors) => {
    const text = (el) => (el.innerText || el.textContent || '').trim().replace(/\s+/g, ' ');
    const meta = {};
    document.querySelectorAll('meta[name], meta[property]').forEach((item) => {
        const key = item.getAttribute('name') || item.getAttribute('property');
        if (key) meta[key] = item.getAttribute('content') || '';
    });
    const elements = (selectors || []).map(({selector}) => ({
        selector,
        count: document.querySelectorAll(selector).length,
        results: Array.from(document.querySelectorAll(selector)).slice(0, 10).map((el) => ({
            text: text(el),
            html: el.innerHTML,
            attributes: Array.from(el.attributes).map((a) => ({name: a.name, value: a.value})),
            bounding_box: (() => { const r = el.getBoundingClientRect(); return {x:r.x,y:r.y,width:r.width,height:r.height}; })(),
        }))
    }));
    return {
        title: document.title || '',
        final_url: location.href,
        language: document.documentElement.lang || '',
        description: meta.description || '',
        meta,
        links: Array.from(document.querySelectorAll('a[href]')).slice(0, 100).map((a) => ({href: a.href, text: text(a)})),
        images: Array.from(document.querySelectorAll('img[src]')).slice(0, 100).map((img) => ({src: img.currentSrc || img.src, alt: img.alt || '', width: img.naturalWidth || 0, height: img.naturalHeight || 0})),
        elements,
    };
}"#;

static SETEXT_H1: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^(.{1,500})\n=+\n?").unwrap());
static SETEXT_H2: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^(.{1,500})\n-+\n?").unwrap());
static CLOSED_ATX: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?m)^(#{3,6}) (.*?)\s+#+\s*$").unwrap());

/// Strip elements markdownify/BeautifulSoup drop before conversion so script
/// and style source never leaks into extracted Markdown. Raw-text elements
/// cannot contain their own end tag per the HTML specification, so a lazy
/// match is correct for script and style; template and noscript are best
/// effort for well-formed input.
static SCRIPT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<script\b[^>]*>.*?</script\s*>").unwrap());
static STYLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<style\b[^>]*>.*?</style\s*>").unwrap());
static TEMPLATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<template\b[^>]*>.*?</template\s*>").unwrap());
static NOSCRIPT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<noscript\b[^>]*>.*?</noscript\s*>").unwrap());
static HEAD_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<head\b[^>]*>.*?</head\s*>").unwrap());

fn visible_html_fragment(source: &str) -> String {
    let mut html = HEAD_RE.replace_all(source, "").to_string();
    html = SCRIPT_RE.replace_all(&html, "").to_string();
    html = STYLE_RE.replace_all(&html, "").to_string();
    html = TEMPLATE_RE.replace_all(&html, "").to_string();
    html = NOSCRIPT_RE.replace_all(&html, "").to_string();
    html
}

pub fn html_to_markdown(source: &str) -> String {
    let mut markdown = html2md::parse_html(&visible_html_fragment(source));
    markdown = SETEXT_H1.replace_all(&markdown, "# $1\n").to_string();
    markdown = SETEXT_H2.replace_all(&markdown, "## $1\n").to_string();
    markdown = CLOSED_ATX.replace_all(&markdown, "$1 $2").to_string();
    while markdown.contains("\n\n\n") {
        markdown = markdown.replace("\n\n\n", "\n\n");
    }
    markdown.trim().to_string()
}

pub fn input_document(request: &crate::contract::RenderRequest) -> RenderResult<String> {
    if request.url.is_some() {
        return Err(RenderError::internal(
            "URL inputs are navigated, not converted to a document",
        ));
    }
    let body = if let Some(html_source) = &request.html {
        normalize_html_source(html_source)?
    } else {
        let source = request.markdown.as_deref().unwrap_or_default();
        if source.trim().is_empty() {
            return Err(RenderError::new(
                "raw_input_empty",
                "Markdown input is empty.",
                422,
                false,
            ));
        }
        let parser = Parser::new(source);
        let mut body = String::new();
        html::push_html(&mut body, parser);
        body
    };
    let base = request
        .base_url
        .as_ref()
        .map(|url| format!("<base href=\"{}\">", escape_html(url)))
        .unwrap_or_default();
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">{}</head><body>{}</body></html>",
        base, body
    ))
}

pub fn extract_article(source: &str, url: Option<&str>) -> RenderResult<(String, String)> {
    let base = Url::parse(url.unwrap_or("https://vipercapture.local/"))
        .unwrap_or_else(|_| Url::parse("https://vipercapture.local/").unwrap());
    let mut cursor = std::io::Cursor::new(source.as_bytes().to_vec());
    let product = readability::extractor::extract(&mut cursor, &base).map_err(|_| RenderError::new(
        "extraction_failed",
        "Could not extract the requested content. Try changing extract_mode or provide cleaner input.",
        422,
        false,
    ).details(json!({"extract_mode":"article"})))?;
    if product.content.trim().is_empty() {
        return Err(RenderError::new(
            "extraction_failed",
            "Could not extract the requested content. Try changing extract_mode or provide cleaner input.",
            422,
            false,
        ).details(json!({"extract_mode":"article"})));
    }
    Ok((product.title, product.content))
}

pub fn build_article_html(title: &str, content: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body><article>{}</article></body></html>",
        escape_html(title),
        content
    )
}

pub fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

pub fn inspect_pdf(bytes: &[u8], max_pages: usize) -> RenderResult<usize> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(RenderError::new(
            "pdf_invalid",
            "Generated PDF is invalid or corrupted.",
            500,
            false,
        ));
    }
    let document = lopdf::Document::load_mem(bytes).map_err(|_| {
        RenderError::new(
            "pdf_invalid",
            "Generated PDF is invalid or corrupted.",
            500,
            false,
        )
    })?;
    let count = document.get_pages().len();
    if count == 0 {
        return Err(RenderError::new(
            "pdf_invalid",
            "Generated PDF is invalid or corrupted.",
            500,
            false,
        ));
    }
    if count > max_pages {
        return Err(RenderError::new(
            "pdf_too_large",
            "Generated PDF exceeds the 50-page output limit.",
            413,
            false,
        )
        .details(json!({"limit": max_pages, "pages": count})));
    }
    Ok(count)
}

pub fn metadata_with_limits(mut metadata: Value) -> Value {
    if let Some(meta) = metadata.get_mut("meta").and_then(Value::as_object_mut)
        && meta.len() > 100
    {
        let keys: Vec<String> = meta.keys().skip(100).cloned().collect();
        for key in keys {
            meta.remove(&key);
        }
    }
    metadata
}
