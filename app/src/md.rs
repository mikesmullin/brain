//! Markdown -> HTML for note bodies.
//!
//! Hand-rolled on purpose: the client is one Rust binary with no JavaScript,
//! and the corpus of docs uses a fixed small subset of Markdown. A crate
//! engine would be more general and more moving parts (dependency tree,
//! vendoring, wasm surface area) than the notes justify.
//!
//! Supported blocks:
//!   * ATX headings, `#` through `######`,
//!   * paragraphs,
//!   * bullet lists (`-`, `*`, `+`) and numbered lists (`1.`, `1)`),
//!     including wrapped continuation lines and indentation-based nesting,
//!   * GFM pipe tables, with a `|---|:--:|` delimiter row and per-column
//!     alignment (a header row without a delimiter row stays prose),
//!   * blockquotes (`> ...`), nested, and holding any of the blocks above,
//!   * thematic breaks (`---`, `***`, `___`),
//!   * fenced code blocks, ``` ... ``` (and ~~~ ... ~~~, for future docs).
//!
//! Supported inline spans:
//!   * backtick code spans,
//!   * `**bold**`,
//!   * `*italic*`,
//!   * `~~strikethrough~~`,
//!   * `[text](url)` links and `![alt](url)` images,
//!   * `[[Class/id]]`, `[[Class/id|display label]]`, and label-only
//!     `[[Entity Label]]` entity wikilinks, rendered as clickable cube pills.
//!
//! Bold, italic and strikethrough recurse, so a span may contain a code span
//! (`**Puppet `china` branch**`) or another span. Everything else is
//! HTML-escaped, so a note can contain `<placeholder>` angle tokens, `&`, or
//! stray `<` `>` without turning into markup.

/// The note body, as HTML.
///
/// A leading `# {slug}` heading - the file's own title, which `to_markdown`
/// writes and the page header already echoes (class kicker + slug) - is
/// dropped; every heading after the first is rendered.
///
/// `db` is the brain this page belongs to. It is part of every entity link's
/// href (`/alpha/e/Product/example`), because the wiki serves several databases and a
/// note's own links must stay inside the one it came from. An empty `db` gives
/// the old single-database shape (`/e/...`) and exists for tests.
pub fn render(md: &str, slug: &str, db: &str) -> String {
    let base = if db.is_empty() { String::new() } else { format!("/{db}") };
    let lines: Vec<&str> = md.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    let title = format!("# {}", slug);

    while i < lines.len() {
        if lines[i].trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some(level) = heading_level(lines[i]) {
            if level == 1 && lines[i].trim() == title {
                i += 1; // the file's own title; the header already shows it.
                continue;
            }
            let s = lines[i].trim_start();
            out.push_str(&heading_tag(level, s[level + 1..].trim_end(), &base));
            i += 1;
        } else if let Some(fence) = fence_start(lines[i]) {
            i += 1;
            let mut body: Vec<&str> = Vec::new();
            while i < lines.len() && lines[i].trim_start() != fence {
                body.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1; // skip the closing fence.
            }
            // A fence with no closer emits the remainder; better a code block
            // than eating the rest of the note.
            out.push_str("<pre><code>");
            for line in &body {
                out.push_str(&escape(line));
                out.push('\n');
            }
            out.push_str("</code></pre>");
        } else if hr_line(lines[i]) {
            out.push_str("<hr>");
            i += 1;
        } else if let Some(aligns) = table_start(&lines, i) {
            let (html, consumed) = parse_table(&lines, i, &aligns, &base);
            out.push_str(&html);
            i += consumed;
        } else if quote_start(lines[i]).is_some() {
            let (html, consumed) = parse_quote(&lines, i, slug, db);
            out.push_str(&html);
            i += consumed;
        } else if let Some(marker) = list_marker(lines[i]) {
            let (html, consumed) = parse_list(&lines, i, &marker, &base);
            out.push_str(&html);
            i += consumed;
        } else {
            // Paragraph: a run of lines that are not blank / heading / fence /
            // table / quote / rule / list. Soft-wrapped lines join into one
            // paragraph *before* inline rendering, so a span may cross the wrap.
            let mut run: Vec<&str> = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if t.is_empty()
                    || heading_level(t).is_some()
                    || fence_start(t).is_some()
                    || hr_line(t)
                    || quote_start(t).is_some()
                    || table_start(&lines, i).is_some()
                    || list_marker(t).is_some()
                {
                    break;
                }
                run.push(t);
                i += 1;
            }
            if !run.is_empty() {
                out.push_str(&format!("<p>{}</p>", inline(&run.join(" "), &base)));
            }
        }
    }
    out
}

fn heading_tag(level: usize, text: &str, base: &str) -> String {
    format!("<h{level}>{}</h{level}>", inline(text, base))
}

/// An ATX heading's level (1..=6) if the line is a heading.
fn heading_level(line: &str) -> Option<usize> {
    let s = line.trim_start();
    let n = s.chars().take_while(|c| *c == '#').count();
    if n == 0 || n > 6 {
        return None;
    }
    // Must be followed by a space (ATX rule). Byte-safe check.
    let after = &s[n..];
    match after.as_bytes().get(0) {
        Some(&b' ') | Some(&b'\t') => Some(n),
        _ => None,
    }
}

/// The closer that ends a fence opened by `line` (``` or ~~~, with or without
/// a language annotation).
fn fence_start(line: &str) -> Option<&'static str> {
    let s = line.trim_start();
    if s.starts_with("```") {
        return Some("```");
    }
    if s.starts_with("~~~") {
        return Some("~~~");
    }
    None
}

/// A thematic break: three or more of `-`, `*` or `_`, spaces allowed between.
///
/// Checked before lists, because `- - -` is a rule and not a bullet holding
/// another bullet.
fn hr_line(line: &str) -> bool {
    let s = line.trim();
    let Some(first) = s.chars().next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut marks = 0;
    for c in s.chars() {
        if c == first {
            marks += 1;
        } else if c != ' ' && c != '\t' {
            return false;
        }
    }
    marks >= 3
}

/// One `>`-quoted line's content, without the marker or the space after it.
fn quote_start(line: &str) -> Option<&str> {
    let s = line.trim_start();
    let rest = s.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')).unwrap_or(rest))
}

struct Marker {
    indent: usize,
    ordered: bool,
    /// Text after the marker.
    content: String,
}

/// One list item marker, or `None`.
fn list_marker(line: &str) -> Option<Marker> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    if let Some(content) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        return Some(Marker {
            indent,
            ordered: false,
            content: content.to_string(),
        });
    }
    // Numbered: one-or-more digits, then `.` or `)`, then end of line or space.
    if let Some(pos) = rest.find(|c: char| c == '.' || c == ')') {
        if pos > 0
            && rest[..pos].chars().all(|c| c.is_ascii_digit())
            && (pos + 1 == rest.len() || rest.as_bytes().get(pos + 1) == Some(&b' '))
        {
            return Some(Marker {
                indent,
                ordered: true,
                content: rest[pos + 1..].to_string(),
            });
        }
    }
    None
}

/// Parse the list block beginning at `lines[i]` (whose item marker is `root`).
/// Returns the HTML and the number of lines the block consumed.
///
/// Items are detected by marker at `root`'s indent. A marker indented deeper
/// than an item opens a nested list. Indented non-marker lines are wrapped
/// continuation of the current item. A blank line ends the list.
fn parse_list(lines: &[&str], i: usize, root: &Marker, base: &str) -> (String, usize) {
    let mut out = String::new();
    out.push_str(if root.ordered { "<ol>" } else { "<ul>" });

    let mut next = i;
    let mut item: Vec<String> = Vec::new();

    macro_rules! emit_item {
        () => {
            if !item.is_empty() {
                // Joined first, then rendered: an item's wrapped continuation
                // lines are prose, and a span may cross the wrap.
                out.push_str("<li>");
                out.push_str(&inline(&item.join(" "), base));
                out.push_str("</li>");
                item.clear();
            }
        };
    }

    while next < lines.len() {
        let line = lines[next];
        if line.trim().is_empty() {
            emit_item!();
            break;
        }
        if let Some(m) = list_marker(line) {
            if m.indent == root.indent {
                // New item: flush the previous one, start this one.
                emit_item!();
                item.push(m.content.clone());
                next += 1;
                continue;
            } else if m.indent > root.indent {
                // Nested list under the current item.
                emit_item!();
                let (nested, consumed) = parse_list(lines, next, &m, base);
                out.push_str(&nested);
                item.clear();
                next += consumed;
                continue;
            }
        }
        // Continuation of the current item (wrapped line).
        if !item.is_empty() {
            item.push(line.trim_start().to_string());
            next += 1;
            continue;
        }
        // A markerless line with no current item: ends the list.
        break;
    }
    emit_item!();

    out.push_str(if root.ordered { "</ol>" } else { "</ul>" });
    (out, next - i)
}

/// A pipe table's column alignment, from the delimiter row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Plain,
    Left,
    Center,
    Right,
}

impl Align {
    fn style(self) -> &'static str {
        match self {
            Align::Plain => "",
            Align::Left => " style=\"text-align: left\"",
            Align::Center => " style=\"text-align: center\"",
            Align::Right => " style=\"text-align: right\"",
        }
    }
}

/// The column alignments if `lines[i]` opens a pipe table.
///
/// GFM needs *both* rows: a header row with an unescaped `|`, and beneath it a
/// row of nothing but dashes and optional alignment colons, one cell per header
/// cell. Requiring the pair is what keeps a paragraph that merely contains a
/// pipe from turning into a table.
fn table_start(lines: &[&str], i: usize) -> Option<Vec<Align>> {
    let header = split_row(lines[i])?;
    let delim = split_row(lines.get(i + 1)?)?;
    if delim.len() != header.len() {
        return None;
    }
    let mut aligns = Vec::with_capacity(delim.len());
    for cell in &delim {
        aligns.push(delim_align(cell)?);
    }
    Some(aligns)
}

/// One cell of the delimiter row -> its alignment.
fn delim_align(cell: &str) -> Option<Align> {
    let c = cell.trim();
    let (left, right) = (c.starts_with(':'), c.ends_with(':'));
    let body = c.strip_prefix(':').unwrap_or(c);
    let body = body.strip_suffix(':').unwrap_or(body);
    if body.is_empty() || !body.chars().all(|ch| ch == '-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Align::Center,
        (true, false) => Align::Left,
        (false, true) => Align::Right,
        (false, false) => Align::Plain,
    })
}

/// One table row as cells. `None` when the line holds no unescaped pipe, which
/// is what tells a header row from prose and ends the table body.
///
/// A pipe inside `[[Class/id|label]]` or inside a code span is part of the
/// cell, not a boundary: the corpus writes wikilinked cells unescaped, and a
/// cell whose content is `[[Service/rclient|RClient]]` is one column, not two.
fn split_row(line: &str) -> Option<Vec<String>> {
    let s = line.trim();
    let bytes = s.as_bytes();
    let mut cells: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut saw_pipe = false;
    let (mut wiki, mut code) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        // `\|` is a literal pipe in a cell, not a cell boundary.
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'|') {
            cur.push('|');
            i += 2;
            continue;
        }
        if bytes[i] == b'|' && !wiki && !code {
            saw_pipe = true;
            cells.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        if bytes[i] == b'`' {
            code = !code;
        } else if !code {
            if !wiki && bytes[i] == b'[' && bytes.get(i + 1) == Some(&b'[') {
                wiki = true;
            } else if wiki && bytes[i] == b']' && bytes.get(i + 1) == Some(&b']') {
                wiki = false;
            }
        }
        let n = utf8_len(bytes[i]);
        cur.push_str(&s[i..i + n]);
        i += n;
    }
    cells.push(cur);
    if !saw_pipe {
        return None;
    }
    // A leading and/or trailing pipe is framing, not a column.
    if cells.first().is_some_and(|c| c.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    if cells.is_empty() {
        return None;
    }
    Some(cells)
}

/// Render the table at `lines[i]` and report the lines consumed.
///
/// Extra cells are dropped and missing ones filled empty, so a ragged row
/// cannot mint a column the header did not declare.
fn parse_table(lines: &[&str], i: usize, aligns: &[Align], base: &str) -> (String, usize) {
    let Some(header) = split_row(lines[i]) else {
        return (String::new(), 0);
    };
    let mut out = String::from("<div class=\"table-wrap\"><table><thead><tr>");
    for (n, align) in aligns.iter().enumerate() {
        let cell = header.get(n).map(String::as_str).unwrap_or("");
        out.push_str(&format!(
            "<th{}>{}</th>",
            align.style(),
            inline(cell.trim(), base)
        ));
    }
    out.push_str("</tr></thead>");

    let mut body = String::new();
    let mut next = i + 2; // header row + delimiter row
    while next < lines.len() {
        let Some(cells) = split_row(lines[next]) else {
            break;
        };
        body.push_str("<tr>");
        for (n, align) in aligns.iter().enumerate() {
            let cell = cells.get(n).map(String::as_str).unwrap_or("");
            body.push_str(&format!(
                "<td{}>{}</td>",
                align.style(),
                inline(cell.trim(), base)
            ));
        }
        body.push_str("</tr>");
        next += 1;
    }
    if !body.is_empty() {
        out.push_str("<tbody>");
        out.push_str(&body);
        out.push_str("</tbody>");
    }
    out.push_str("</table></div>");
    (out, next - i)
}

/// Render the blockquote at `lines[i]` and report the lines consumed.
///
/// The quoted lines are unmarked and rendered by `render` itself, so a quote
/// may hold paragraphs, lists, tables or another quote without this function
/// knowing how any of them look.
fn parse_quote(lines: &[&str], i: usize, slug: &str, db: &str) -> (String, usize) {
    let mut inner: Vec<&str> = Vec::new();
    let mut next = i;
    while next < lines.len() {
        let line = lines[next];
        if let Some(rest) = quote_start(line) {
            inner.push(rest);
            next += 1;
            continue;
        }
        if line.trim().is_empty() {
            // A blank line ends the quote — unless the quote resumes past it,
            // in which case it is one quote with a paragraph break.
            let mut j = next + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() && quote_start(lines[j]).is_some() {
                inner.push("");
                next = j;
                continue;
            }
            break;
        }
        let t = line.trim_start();
        if heading_level(t).is_some()
            || fence_start(t).is_some()
            || hr_line(t)
            || quote_start(t).is_some()
            || table_start(lines, next).is_some()
            || list_marker(t).is_some()
        {
            break;
        }
        // Lazy continuation: quoted prose that dropped its marker.
        inner.push(t);
        next += 1;
    }
    let html = render(&inner.join("\n"), slug, db);
    (format!("<blockquote>{html}</blockquote>"), next - i)
}

/// HTML-escape; the only place literal text becomes markup-safe.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The byte length of the UTF-8 character starting with `b`.
fn utf8_len(b: u8) -> usize {
    match b {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

/// Inline spans: code, wikilinks, links, images, bold, italic, strikethrough,
/// and escape.
///
/// One left-to-right scan: the earliest token in the remaining text wins, and
/// a span's contents are handed back to `inline`, so nesting works. Collapsed
/// spans (`**` with no closer, a lone `[`) fall through to literal text.
pub fn inline(s: &str, base: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        // Earliest token start in the remaining text.
        let mut best: Option<(usize, u8)> = None;
        for ch in ['`', '[', '*', '~', '!'] {
            if let Some(p) = rest.find(ch) {
                if best.map_or(true, |(q, _)| p < q) {
                    best = Some((p, ch as u8));
                }
            }
        }
        let Some((p, tok)) = best else {
            out.push_str(&escape(rest));
            break;
        };
        if p > 0 {
            // Ordinary prose before the token.
            out.push_str(&escape(&rest[..p]));
        }
        let at = &rest[p..];
        let emitted = match tok {
            b'`' => code_span(at),
            b'[' => bracket(at, base),
            b'*' => emphasis(at, base),
            b'~' => strike(at, base),
            // `!` is markup only as the head of an image.
            b'!' if at.starts_with("![") => image(at),
            _ => None,
        };
        match emitted {
            Some((html, len)) => {
                out.push_str(&html);
                i += p + len;
            }
            None => {
                let n = utf8_len(at.as_bytes()[0]);
                out.push_str(&escape(&at[..n]));
                i += p + n;
            }
        }
    }
    out
}

/// A backtick code span. Contents are escaped and immune to every other span.
fn code_span(at: &str) -> Option<(String, usize)> {
    let run = at.chars().take_while(|c| *c == '`').count();
    let delim = &at[..run];
    let close = at[run..].find(delim)?;
    let body = &at[run..run + close];
    // GFM strips one space of padding on each side when the span is padded.
    let body = if body.starts_with(' ') && body.ends_with(' ') && body.len() > 1 {
        &body[1..body.len() - 1]
    } else {
        body
    };
    Some((
        format!("<code>{}</code>", escape(body)),
        run + close + run,
    ))
}

/// `[[Class/id]]`, `[[Class/id|label]]`, `[text](url)`.
fn bracket(at: &str, base: &str) -> Option<(String, usize)> {
    if at.starts_with("[[") {
        if let Some(close) = at[2..].find("]]") {
            if let Some(pill) = wikilink_pill(&at[2..2 + close], base) {
                return Some((pill, 2 + close + 2));
            }
        }
    }
    let close = at[1..].find(']')? + 1;
    if at.as_bytes().get(close + 1) != Some(&b'(') {
        return None;
    }
    let paren = at[close + 1..].find(')')?;
    let text = inline(&at[1..close], base);
    let raw_url = &at[close + 2..close + 1 + paren];
    // A root-relative entity link inside a note belongs to this note's brain,
    // not to whichever one the reader switched to.
    let prefixed;
    let url = escape(if raw_url.starts_with("/e/") {
        prefixed = format!("{base}{raw_url}");
        prefixed.as_str()
    } else {
        raw_url
    });
    Some((format!("<a href=\"{url}\">{text}</a>"), close + 2 + paren))
}

/// `![alt](url)`.
fn image(at: &str) -> Option<(String, usize)> {
    let close = at[2..].find(']')? + 2;
    if at.as_bytes().get(close + 1) != Some(&b'(') {
        return None;
    }
    let paren = at[close + 1..].find(')')?;
    let alt = &at[2..close];
    let src = escape(&at[close + 2..close + 1 + paren]);
    Some((
        format!("<img src=\"{src}\" alt=\"{}\">", escape(alt)),
        close + 2 + paren,
    ))
}

/// `**bold**` and `*italic*`.
fn emphasis(at: &str, base: &str) -> Option<(String, usize)> {
    if at.starts_with("**") {
        if let Some(close) = find_span_close(&at[2..], "**") {
            return Some((
                format!("<strong>{}</strong>", inline(&at[2..2 + close], base)),
                2 + close + 2,
            ));
        }
        // An unclosed `**` is literal; do not re-read it as italic.
        return None;
    }
    let close = find_span_close(&at[1..], "*")?;
    // ...and only when the closing `*` is not itself half of a bold.
    if at.as_bytes().get(close + 2) == Some(&b'*') {
        return None;
    }
    Some((
        format!("<em>{}</em>", inline(&at[1..1 + close], base)),
        1 + close + 1,
    ))
}

/// `~~strikethrough~~`.
fn strike(at: &str, base: &str) -> Option<(String, usize)> {
    if !at.starts_with("~~") {
        return None;
    }
    let close = find_span_close(&at[2..], "~~")?;
    Some((
        format!("<del>{}</del>", inline(&at[2..2 + close], base)),
        2 + close + 2,
    ))
}

/// The next occurrence of `delim` in `s`, treating backtick code spans as
/// atomic: a delimiter inside `` `code` `` is content, not punctuation, but a
/// span may still *contain* a code span.
fn find_span_close(s: &str, delim: &str) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with('`') {
            let run = rest.chars().take_while(|c| *c == '`').count();
            match rest[run..].find(&rest[..run]) {
                Some(close) => {
                    i += run + close + run;
                    continue;
                }
                // An unclosed code span swallows the rest of the line.
                None => return None,
            }
        }
        if rest.starts_with(delim) {
            return Some(i);
        }
        i += utf8_len(s.as_bytes()[i]);
    }
    None
}

/// Strip the small amount of Markdown punctuation LLMs commonly leak into
/// wikilink tokens. The result is escaped later, when it enters HTML.
fn strip_markup(s: &str) -> String {
    s.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim()
        .to_string()
}

/// Keep a wikilink navigable and safe as an internal `/e/...` path.
fn sanitize_slug(raw: &str) -> Option<String> {
    let raw = strip_markup(raw);
    if raw.is_empty() || raw.contains('#') {
        return None;
    }
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/') {
            if c == '/' && out.ends_with('/') {
                continue;
            }
            out.push(c);
        } else if !out.is_empty() && !out.ends_with(['-', '/']) {
            out.push('-');
        }
    }
    let slug = out.trim_matches(|c| c == '-' || c == '/').to_string();
    (!slug.is_empty()).then_some(slug)
}

/// `[[Class/id]]`, `[[Class/id|display label]]`, or `[[Entity Label]]` as
/// a navigable entity pill. Label-only targets are resolved by the SPA when
/// clicked; canonical Class/id targets can navigate immediately.
fn wikilink_pill(raw: &str, base: &str) -> Option<String> {
    let (raw_target, raw_label) = raw.split_once('|').unwrap_or((raw, ""));
    let target = strip_markup(raw_target);
    if target.is_empty() || target.contains('#') {
        return None;
    }
    let explicit = strip_markup(raw_label);
    if target.contains('/') {
        let slug = sanitize_slug(&target)?;
        let label = if explicit.is_empty() {
            slug.rsplit('/').next().unwrap_or(&slug).to_string()
        } else {
            explicit
        };
        let escaped_slug = escape(&slug);
        return Some(format!(
            r#"<a class="entity-link entity-pill entity-badge" href="{base}/e/{escaped_slug}" data-entity="{escaped_slug}" title="{escaped_slug}"><i class="ph ph-cube entity-pill-icon" aria-hidden="true"></i><span class="entity-pill-label">{}</span></a>"#,
            escape(&label)
        ));
    }
    let label = if explicit.is_empty() {
        target.clone()
    } else {
        explicit
    };
    let escaped_target = escape(&target);
    Some(format!(
        r#"<a class="entity-link entity-pill entity-badge" href="{base}/e/{escaped_target}" data-entity="{escaped_target}" data-entity-label="true" title="{escaped_target}"><i class="ph ph-cube entity-pill-icon" aria-hidden="true"></i><span class="entity-pill-label">{}</span></a>"#,
        escape(&label)
    ))
}

/// One line of note prose as HTML — a search snippet.
///
/// A snippet is a fragment cut out of a note, so it is rendered with the same
/// inline grammar the note itself uses: `[[Class/id|Label]]` becomes an entity
/// badge, `**bold**` and `` `code` `` render, everything else is escaped. No
/// block structure, though: headings, lists and fences in a fragment are
/// truncation artifacts, and rendering them would put a half-list inside a
/// paragraph.
pub fn snippet(text: &str, db: &str) -> String {
    let base = if db.is_empty() { String::new() } else { format!("/{db}") };
    inline(trim_dangling_wikilink(text), &base)
}

/// A snippet is cut at a character budget, so the last `[[Class/id|Label` can be
/// missing its `]]`. Rendering that as prose shows the syntax instead of the
/// entity, and no badge can be built from half a slug — so the fragment ends
/// before it. Only the *last* opener is considered: earlier ones are closed or
/// are genuine literal text.
fn trim_dangling_wikilink(text: &str) -> &str {
    match text.rfind("[[") {
        Some(open) if !text[open..].contains("]]") => &text[..open],
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_leading_slug_title() {
        let src = "# Item/mandrake\n\nMandrake is a vegetable.\n\n## Cooking\n\nRoast it.\n";
        let html = render(src, "Item/mandrake", "dst");
        assert!(!html.starts_with("<h1>"), "{html}");
        assert!(html.contains("<h2>Cooking</h2>"), "{html}");
        assert!(html.contains("<p>Mandrake is a vegetable."), "{html}");
    }

    #[test]
    fn renders_square_wikilinks_as_entity_pills() {
        let src = "See [[Item/mandrake]] and [[Food/mandrake_soup|Mandrake Soup]].";
        let html = render(src, "Item/mandrake", "dst");
        assert!(
            html.contains("class=\"entity-link entity-pill entity-badge\""),
            "{html}"
        );
        assert!(html.contains("ph ph-cube entity-pill-icon"), "{html}");
        assert!(html.contains("href=\"/dst/e/Item/mandrake\""), "{html}");
        assert!(
            html.contains("<span class=\"entity-pill-label\">mandrake</span>"),
            "{html}"
        );
        assert!(
            html.contains("<span class=\"entity-pill-label\">Mandrake Soup</span>"),
            "{html}"
        );
        assert!(html.contains("See "), "{html}");
    }

    #[test]
    fn snippet_renders_wikilinks_as_badges_and_escapes_the_rest() {
        let src = "Mandrake Soup via [[Item/mandrake|Mandrake]] and [[Food/mandrake_soup]] <b>&";
        let html = snippet(src, "dst");
        assert!(
            html.contains("href=\"/dst/e/Item/mandrake\""),
            "{html}"
        );
        assert!(
            html.contains("<span class=\"entity-pill-label\">Mandrake</span>"),
            "{html}"
        );
        assert!(html.contains("entity-badge"), "{html}");
        assert!(html.contains("&lt;b&gt;&amp;"), "{html}");
        // A snippet is inline: no paragraph wrapper, no block elements.
        assert!(!html.contains("<p>"), "{html}");
    }

    #[test]
    fn snippet_drops_a_wikilink_cut_mid_token() {
        let src = "naming.name: Mandrake Soup # Food/mandrake_soup [[Item/mandr";
        let html = snippet(src, "dst");
        assert!(!html.contains("[["), "{html}");
        assert!(html.contains("Mandrake Soup # Food/mandrake_soup"), "{html}");
        assert!(!html.contains("Item/mandra&lt;"), "{html}");
    }

    #[test]
    fn renders_headings_lists_code_bold_italic_links() {
        let src = "## Head\n\n`code` span and **bold** and *ital* and [ext](https://x) [[slug]] and <tag> angle\n- bullet one\n- bullet two with **bold**\n\n1. ordered\n2. two\n\n`fence` end\n```fence1```\nblock code <tag> line\n```fence1```\n";
        let html = render(src, "unrelated", "");
        assert!(html.contains("<h2>Head</h2>"), "{html}");
        assert!(html.contains("<code>code</code>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<em>ital</em>"), "{html}");
        assert!(html.contains("&lt;tag&gt;"), "{html}");
        assert!(html.contains("<ul>"), "{html}");
        assert!(html.contains("<ol>"), "{html}");
        assert!(html.contains("https://x"), "{html}");
        assert!(html.contains("/e/slug"), "{html}");
        assert!(html.contains("<pre><code>"), "{html}");
    }

    #[test]
    fn renders_a_pipe_table_with_alignment_and_inline_spans() {
        let src = "# Service/x\n\n| Concern | Answer |\n|:--|--:|\n| Compute | `ECS` **only** |\n| DNS | [[System/pdns\\|PDNS]] |\n\nAfter.\n";
        let html = render(src, "Service/x", "dst");
        assert!(html.contains("<table><thead><tr>"), "{html}");
        assert!(
            html.contains("<th style=\"text-align: left\">Concern</th>"),
            "{html}"
        );
        assert!(
            html.contains("<th style=\"text-align: right\">Answer</th>"),
            "{html}"
        );
        assert!(html.contains("<td style=\"text-align: left\">Compute</td>"), "{html}");
        assert!(html.contains("<code>ECS</code>"), "{html}");
        assert!(html.contains("<strong>only</strong>"), "{html}");
        assert!(html.contains("href=\"/dst/e/System/pdns\""), "{html}");
        assert!(html.contains("<tbody>"), "{html}");
        assert!(html.contains("<p>After.</p>"), "{html}");
        assert!(!html.contains("|---"), "{html}");
    }

    #[test]
    fn a_pipe_inside_a_wikilink_or_code_span_stays_in_its_cell() {
        let src = "| Layer | What |\n|---|---|\n| Cloud | [[Cloud/alibaba|Alibaba]] ECS |\n| Flag | `a|b` |\n";
        let html = render(src, "unrelated", "db");
        assert!(html.contains("<td>Cloud</td>"), "{html}");
        assert!(
            html.contains("<span class=\"entity-pill-label\">Alibaba</span>"),
            "{html}"
        );
        assert!(html.contains("<code>a|b</code>"), "{html}");
        // two columns, four cells
        assert_eq!(html.matches("<td").count(), 4, "{html}");
    }

    #[test]
    fn a_span_may_cross_a_soft_wrapped_line() {
        let src = "Called **\"Classic\nGames v2\"** now.\n\n- **Toolchain truth: gcc 4.8.5, living in the CI\n  docker image.** No modern gcc.\n";
        let html = render(src, "unrelated", "");
        assert!(
            html.contains("<strong>&quot;Classic Games v2&quot;</strong>"),
            "{html}"
        );
        assert!(
            html.contains("<li><strong>Toolchain truth: gcc 4.8.5, living in the CI docker image.</strong>"),
            "{html}"
        );
    }

    #[test]
    fn a_pipe_without_a_delimiter_row_stays_prose() {        let src = "a | b in a sentence\nand another | pipe\n";
        let html = render(src, "unrelated", "");
        assert!(!html.contains("<table>"), "{html}");
        assert!(html.contains("<p>a | b in a sentence"), "{html}");
    }

    #[test]
    fn renders_blockquotes_with_nested_blocks() {
        let src = "> This brain is a seed: text\n> continues here.\n>\n> - one\n> - two\n\nAfter.\n";
        let html = render(src, "unrelated", "dst");
        assert!(html.contains("<blockquote>"), "{html}");
        assert!(html.contains("<p>This brain is a seed: text continues here.</p>"), "{html}");
        assert!(html.contains("<li>one</li>"), "{html}");
        assert!(html.contains("<p>After.</p>"), "{html}");
        // the list and the paragraph are inside the quote, the last one is not
        assert!(html.ends_with("<p>After.</p>"), "{html}");
    }

    #[test]
    fn renders_thematic_breaks() {
        let html = render("above\n\n---\n\nbelow\n", "unrelated", "");
        assert!(html.contains("<hr>"), "{html}");
        assert!(html.contains("<p>above</p>"), "{html}");
        assert!(html.contains("<p>below</p>"), "{html}");
    }

    #[test]
    fn emphasis_may_contain_a_code_span() {
        let html = render("**Puppet `china` branch** and *from the `map`*\n", "unrelated", "");
        assert!(
            html.contains("<strong>Puppet <code>china</code> branch</strong>"),
            "{html}"
        );
        assert!(html.contains("<em>from the <code>map</code></em>"), "{html}");
    }

    #[test]
    fn a_star_inside_a_code_span_is_not_emphasis() {
        let html = render("call `a * b` now\n", "unrelated", "");
        assert!(html.contains("<code>a * b</code>"), "{html}");
        assert!(!html.contains("<em>"), "{html}");
    }

    #[test]
    fn renders_strikethrough_and_images() {
        let html = render("~~gone~~ and ![shot](/img/a.png)\n", "unrelated", "");
        assert!(html.contains("<del>gone</del>"), "{html}");
        assert!(html.contains("<img src=\"/img/a.png\" alt=\"shot\">"), "{html}");
    }
}
