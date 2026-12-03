use dprint_core::formatting::PrintItems;
use dprint_core::formatting::Signal;
use dprint_core::formatting::ir_helpers::with_indent_times;
use lax_core::FlowClass;
use lax_core::FlowPrinter;
use lax_core::contains_directive;
use lax_core::push_comment;
use lax_core::push_text;

use std::cell::RefCell;

use super::parser::Node;
use super::tokenizer::is_raw_element;
use crate::configuration::Configuration;
use crate::format_text::ExternalFormatter;

/// Elements that flow with surrounding text. Whitespace around them renders,
/// so content containing them is never restructured. Everything not on this
/// list, including unknown elements and components, is treated as block.
const INLINE_ELEMENTS: &[&str] = &[
  "a", "abbr", "b", "bdi", "bdo", "br", "button", "cite", "code", "data", "dfn", "em", "i", "img", "input", "kbd",
  "label", "mark", "meter", "noscript", "object", "output", "progress", "q", "ruby", "s", "samp", "select", "slot",
  "small", "span", "strong", "sub", "sup", "time", "u", "var", "wbr",
];

fn is_inline(name: &str) -> bool {
  INLINE_ELEMENTS.iter().any(|e| e.eq_ignore_ascii_case(name))
}

struct Context<'a> {
  source: &'a str,
  ignore_directive: &'a str,
  line_width: u32,
  indent_width: usize,
  use_tabs: bool,
  flow_indent: u8,
  external: Option<&'a ExternalFormatter<'a>>,
  external_error: &'a RefCell<Option<anyhow::Error>>,
}

pub fn generate(
  nodes: &[Node],
  source: &str,
  config: &Configuration,
  external: Option<&ExternalFormatter>,
  external_error: &RefCell<Option<anyhow::Error>>,
) -> PrintItems {
  let mut items = PrintItems::new();
  let ctx = Context {
    source,
    ignore_directive: &config.ignore_node_comment_text,
    line_width: config.line_width,
    indent_width: usize::from(config.indent_width),
    use_tabs: config.use_tabs,
    flow_indent: 0,
    external,
    external_error,
  };
  if can_restructure(nodes, false, true) {
    gen_structural_children(nodes, &mut items, &ctx);
  } else {
    // a document with top level text flows as written
    gen_flow_children(nodes, &mut items, &ctx);
  }
  items.push_signal(Signal::NewLine);
  items
}

fn is_block_node(node: &Node) -> bool {
  match node {
    Node::Element { name, .. } => !is_inline(name),
    Node::Comment { .. } | Node::Verbatim { .. } => true,
    _ => false,
  }
}

/// True when the children can be put one per line without changing what the
/// markup renders as.
///
/// Restructuring writes a newline into every gap: after the open tag,
/// between children, and before the close tag. Whitespace that contains a
/// newline renders as a single space no matter how it is indented, so a gap
/// where the author already had a line break is always safe to renormalize.
/// A gap with no line break is only safe when both of its sides are block
/// level, where whitespace does not render at all. Text pins everything.
///
/// At the document root there are no enclosing tags, so nothing is ever
/// written into the edge gaps and they are always safe.
fn can_restructure(children: &[Node], parent_inline: bool, root: bool) -> bool {
  if children
    .iter()
    .any(|c| matches!(c, Node::Text { .. } | Node::RawText { .. }))
  {
    return false;
  }
  let mut prev_side_block = !parent_inline;
  let mut gap_has_newline = root;
  for child in children {
    if let Node::Whitespace { newlines, .. } = child {
      if *newlines > 0 {
        gap_has_newline = true;
      }
      continue;
    }
    let gap_safe = gap_has_newline || (prev_side_block && is_block_node(child));
    if !gap_safe {
      return false;
    }
    gap_has_newline = false;
    prev_side_block = is_block_node(child);
  }
  root || gap_has_newline || (prev_side_block && !parent_inline)
}

fn gen_structural_children(nodes: &[Node], items: &mut PrintItems, ctx: &Context) {
  let mut first = true;
  let mut pending_blank = false;
  let mut ignore_next = false;
  for node in nodes {
    if let Node::Whitespace { newlines, .. } = node {
      if *newlines >= 2 {
        pending_blank = true;
      }
      continue;
    }
    if !first {
      items.push_signal(Signal::NewLine);
    }
    if pending_blank && !first {
      items.push_signal(Signal::NewLine);
    }
    pending_blank = false;
    first = false;
    let is_comment = matches!(node, Node::Comment { .. });
    if ignore_next && !is_comment {
      let (start, end) = node.span();
      push_text(items, ctx.source[start..end].trim_end());
      ignore_next = false;
      continue;
    }
    if let Node::Comment { text, .. } = node
      && contains_directive(text, ctx.ignore_directive)
    {
      ignore_next = true;
    }
    gen_node(node, items, ctx);
  }
}

/// Prints a node list whose gaps are whitespace sensitive. Every byte between
/// the nodes is kept exactly as written, so nothing that renders can move, but
/// each element still formats its own interior: it decides on its own whether
/// its children can be restructured, and script and style bodies still reach
/// the external formatter.
///
/// This is what a document with top level text gets. Emitting the whole source
/// verbatim instead would mean that a single unpinnable text run, such as a
/// Svelte `{#if}` block or a bare `{expr}` at the root, silently turned off
/// formatting for every element in the file.
fn gen_flow_children(nodes: &[Node], items: &mut PrintItems, ctx: &Context) {
  let mut prev_end: Option<usize> = None;
  for node in nodes {
    let (start, end) = node.span();
    // anything the parser did not attribute to a node, such as the whitespace
    // between two of them, is copied across untouched
    if let Some(prev_end) = prev_end
      && prev_end < start
    {
      push_text(items, &ctx.source[prev_end..start]);
    }
    match node {
      Node::Element { .. } => gen_flow_element(node, items, ctx),
      // text keeps its `{{ }}` interpolations formatted, matching what the
      // verbatim path used to do for the document as a whole
      _ => push_content(items, &ctx.source[start..end], ctx),
    }
    prev_end = Some(end);
  }
}

fn gen_flow_element(node: &Node, items: &mut PrintItems, ctx: &Context) {
  let before = &ctx.source[..node.span().0];
  let before_indent = before.trim_end_matches([' ', '\t']);
  let indent = &before[before_indent.len()..];
  if ctx.indent_width == 0 || indent.is_empty() || (!before_indent.is_empty() && !before_indent.ends_with('\n')) {
    gen_node(node, items, ctx);
    return;
  }

  let (unit, width) = if ctx.use_tabs {
    (b'\t', 1)
  } else {
    (b' ', ctx.indent_width)
  };
  // Adopt the source indentation when the printer can reproduce it.
  if !indent.len().is_multiple_of(width) || !indent.bytes().all(|byte| byte == unit) {
    gen_node(node, items, ctx);
    return;
  }
  let Ok(base) = u8::try_from(indent.len() / width) else {
    gen_node(node, items, ctx);
    return;
  };
  // dprint stores its indentation level in a u8.
  if !subtree_fits_indent(node, u8::MAX - base) {
    gen_node(node, items, ctx);
    return;
  }

  // The first line already has its source indentation. Render generated
  // continuations relative to it so a template's surrounding layout survives.
  let ctx = Context {
    flow_indent: base,
    ..*ctx
  };
  let mut element = PrintItems::new();
  gen_node(node, &mut element, &ctx);
  items.extend(with_indent_times(element, u32::from(base)));
}

fn subtree_fits_indent(node: &Node, remaining: u8) -> bool {
  match node {
    Node::Element { children, .. } => remaining
      .checked_sub(1)
      .is_some_and(|remaining| children.iter().all(|child| subtree_fits_indent(child, remaining))),
    _ => true,
  }
}

fn gen_node(node: &Node, items: &mut PrintItems, ctx: &Context) {
  match node {
    Node::Comment { text, .. } => push_comment(items, ctx.source, text),
    Node::Text { span } => {
      push_content(items, &ctx.source[span.0..span.1], ctx);
    }
    Node::Verbatim { span } | Node::RawText { span } => {
      push_text(items, &ctx.source[span.0..span.1]);
    }
    Node::Whitespace { .. } => {}
    Node::Element {
      name,
      attrs,
      self_closing,
      complete,
      newlines_before_close,
      children,
      closed,
      span,
    } => {
      gen_open_tag(
        name,
        attrs,
        *self_closing,
        *complete,
        *newlines_before_close,
        items,
        ctx,
      );
      if !*complete
        || *self_closing
        || super::parser::VOID_ELEMENTS
          .iter()
          .any(|v| v.eq_ignore_ascii_case(name))
      {
        return;
      }
      let parent_inline = is_inline(name);
      if is_raw_element(name) {
        if let Some(formatted) = format_embedded(name, attrs, children, ctx) {
          if formatted.trim().is_empty() {
            if *closed {
              items.push_string(format!("</{}>", name));
            }
            return;
          }
          // External script and style text can include whitespace-sensitive
          // values. Keep its existing relative indentation in text flow.
          for _ in 0..ctx.flow_indent {
            items.push_signal(Signal::FinishIndent);
          }
          for line in formatted.trim_end().split('\n') {
            items.push_signal(Signal::NewLine);
            lax_core::push_text_line(items, line.trim_end_matches('\r'));
          }
          for _ in 0..ctx.flow_indent {
            items.push_signal(Signal::StartIndent);
          }
          if *closed {
            items.push_signal(Signal::NewLine);
            items.push_string(format!("</{}>", name));
          }
          return;
        }
        // raw contents are preserved byte for byte, together with the close
        // tag, so that no whitespace is ever inserted before it; whitespace
        // before `</pre>` would render
        if let Some(first) = children.first() {
          let start = first.span().0;
          let end = if *closed {
            span.1
          } else {
            children.last().unwrap().span().1
          };
          push_text(items, &ctx.source[start..end]);
        } else if *closed {
          items.push_string(format!("</{}>", name));
        }
        return;
      }
      if children.iter().all(|c| matches!(c, Node::Whitespace { .. })) {
        if parent_inline && !children.is_empty() {
          // whitespace inside an inline element renders
          let start = children.first().unwrap().span().0;
          let end = children.last().unwrap().span().1;
          push_text(items, &ctx.source[start..end]);
        }
        // otherwise nothing but whitespace collapses
      } else if can_restructure(children, parent_inline, false) {
        items.push_signal(Signal::StartIndent);
        items.push_signal(Signal::NewLine);
        gen_structural_children(children, items, ctx);
        items.push_signal(Signal::FinishIndent);
        // the newline puts the close tag on its own line; with no close
        // tag in the source there is nothing to put there
        if *closed {
          items.push_signal(Signal::NewLine);
        }
      } else {
        // mixed content is whitespace sensitive and stays as written, except
        // that `{{ }}` interpolations inside it are still formatted
        let start = children.first().map(|c| c.span().0).unwrap();
        let end = children.last().map(|c| c.span().1).unwrap();
        push_content(items, &ctx.source[start..end], ctx);
      }
      if *closed {
        items.push_string(format!("</{}>", name));
      }
    }
  }
}

fn gen_open_tag(
  name: &str,
  attrs: &[super::tokenizer::Attr],
  self_closing: bool,
  complete: bool,
  newlines_before_close: u32,
  items: &mut PrintItems,
  ctx: &Context,
) {
  items.push_string(format!("<{}", name));
  if !attrs.is_empty() {
    let mut flow = FlowPrinter::new(items, false);
    for attr in attrs {
      flow.token(
        items,
        FlowClass::Whitespace {
          newlines: attr.newlines_before,
        },
        |_| {},
      );
      let text = attr.text;
      flow.token(items, FlowClass::Other, |items| push_text(items, text));
    }
    flow.finish(items);
  }
  let _ = ctx;
  if !complete {
    // the file ended inside this tag; nothing is manufactured
    return;
  }
  // when the author put the closing bracket on its own line, keep it there
  // at the tag's indent, the same way attribute newlines are preserved
  if newlines_before_close > 0 {
    items.push_signal(Signal::NewLine);
    if self_closing {
      items.push_string("/>".to_string());
    } else {
      items.push_string(">".to_string());
    }
  } else if self_closing {
    items.push_string(" />".to_string());
  } else {
    items.push_string(">".to_string());
  }
}

/// Pushes a run of source text, formatting any `{{ }}` interpolations in it.
fn push_content(items: &mut PrintItems, text: &str, ctx: &Context) {
  match format_interpolations(text, ctx) {
    Some(formatted) => push_text(items, &formatted),
    None => push_text(items, text),
  }
}

/// Formats the expressions inside `{{ ... }}` interpolations in a run of text,
/// returning the rewritten text when anything changed. Each interpolation
/// interior is handed to the external formatter as an expression; the braces
/// are normalized to `{{ expr }}`. Triple braces (`{{{ }}}`, raw mustache) are
/// left alone, and anything the formatter cannot parse as an expression
/// (template filters, partials, plain text) stays exactly as written, so this
/// never reinterprets non-JavaScript interpolations. Only the expression
/// interior moves; all surrounding text and whitespace is preserved.
fn format_interpolations(text: &str, ctx: &Context) -> Option<String> {
  let external = ctx.external?;
  if !text.contains("{{") {
    return None;
  }
  let b = text.as_bytes();
  let mut out = String::new();
  let mut last = 0;
  let mut i = 0;
  let mut changed = false;
  while i + 1 < b.len() {
    // a `{{` that is not part of a `{{{ }}}` raw block on either side
    let is_open = b[i] == b'{' && b[i + 1] == b'{' && b.get(i + 2) != Some(&b'{') && (i == 0 || b[i - 1] != b'{');
    if is_open
      && let Some(close) = find_double_close(b, i + 2)
      && let Some(expr) = format_interpolation_expr(external, &text[i + 2..close], ctx)
    {
      let replacement = format!("{{{{ {} }}}}", expr);
      // only count as a change when the braces or expression actually move
      if replacement != text[i..close + 2] {
        changed = true;
      }
      out.push_str(&text[last..i]);
      out.push_str(&replacement);
      last = close + 2;
      i = close + 2;
      continue;
    }
    i += 1;
  }
  if !changed {
    return None;
  }
  out.push_str(&text[last..]);
  Some(out)
}

/// Index of the first `}}` at or after `from`, if any.
fn find_double_close(b: &[u8], from: usize) -> Option<usize> {
  let mut j = from;
  while j + 1 < b.len() {
    if b[j] == b'}' && b[j + 1] == b'}' {
      return Some(j);
    }
    j += 1;
  }
  None
}

/// Formats a single interpolation interior as a JavaScript expression. Returns
/// None (keep verbatim) when it is empty, the formatter declines or errors
/// (not valid JS), or the result would span multiple lines, since an
/// interpolation cannot contain a line break. A parse error here is expected
/// for non-JS interpolations and is deliberately not recorded as a failure.
fn format_interpolation_expr(external: &ExternalFormatter, inner: &str, ctx: &Context) -> Option<String> {
  let trimmed = inner.trim();
  if trimmed.is_empty() {
    return None;
  }
  // Mustache/Handlebars control tags (`{{#section}}`, `{{/section}}`,
  // `{{^inverted}}`, `{{> partial}}`, `{{& unescaped}}`, `{{! comment}}`,
  // `{{= =}}`, `{{.}}` and the inheritance sigils `{{< }}`/`{{$ }}`) are not
  // JavaScript expressions, so they must never be handed to the JS formatter
  // and must stay exactly as written. We skip them explicitly rather than
  // relying on the formatter to reject them: a permissive parser happily reads
  // `#section` as a private-name reference and would otherwise space it to
  // `{{ #section }}`, which is wrong and asymmetric with the closing tag.
  if is_mustache_sigil(trimmed.as_bytes()[0]) {
    return None;
  }
  let formatted = match external("ts", trimmed, ctx.line_width) {
    Ok(Some(formatted)) => formatted,
    _ => return None,
  };
  // the external formatter formats a statement; drop the trailing semicolon
  // and surrounding whitespace to recover the expression
  let formatted = formatted.trim().trim_end_matches(';').trim_end();
  if formatted.is_empty() || formatted.contains('\n') {
    return None;
  }
  Some(formatted.to_string())
}

/// Whether `c` is a leading sigil that marks a Mustache/Handlebars control tag
/// rather than a plain interpolated expression. Such tags are left verbatim.
fn is_mustache_sigil(c: u8) -> bool {
  matches!(c, b'#' | b'/' | b'^' | b'>' | b'&' | b'!' | b'=' | b'<' | b'$' | b'.')
}

/// Runs the external formatter over a script or style body. Returns None
/// when there is no external formatter, the element is not embeddable, the
/// formatter declined, or it failed, in which case the error is recorded
/// and the contents stay verbatim for this pass.
fn format_embedded(name: &str, attrs: &[super::tokenizer::Attr], children: &[Node], ctx: &Context) -> Option<String> {
  let external = ctx.external?;
  let kind = if name.eq_ignore_ascii_case("style") {
    "css"
  } else if name.eq_ignore_ascii_case("script") {
    "js"
  } else {
    return None;
  };
  let lang = attr_value(attrs, "lang")
    .or_else(|| attr_value(attrs, "type"))
    .unwrap_or(kind);
  let (start, end) = match (children.first(), children.last()) {
    (Some(first), Some(last)) => (first.span().0, last.span().1),
    _ => return None,
  };
  // hand the content to the external formatter with its common indentation
  // stripped; the formatted result is reindented to the element's level, so
  // stripping first makes the round trip a fixed point even when the inner
  // formatter keeps comment interiors at absolute columns
  let content = dedent(&ctx.source[start..end]);
  match external(lang, &content, ctx.line_width) {
    Ok(result) => result,
    Err(error) => {
      ctx.external_error.borrow_mut().get_or_insert(error);
      None
    }
  }
}

fn attr_value<'a>(attrs: &[super::tokenizer::Attr<'a>], name: &str) -> Option<&'a str> {
  for attr in attrs {
    let text = attr.text;
    let Some(eq) = text.find('=') else { continue };
    if !text[..eq].trim().eq_ignore_ascii_case(name) {
      continue;
    }
    let value = text[eq + 1..].trim();
    let value = value
      .strip_prefix('"')
      .and_then(|v| v.strip_suffix('"'))
      .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
      .unwrap_or(value);
    return Some(value);
  }
  None
}

/// Strips the longest common leading whitespace prefix from every non empty
/// line.
fn dedent(text: &str) -> String {
  let mut common: Option<&str> = None;
  for line in text.split('\n') {
    if line.trim().is_empty() {
      continue;
    }
    let leading = &line[..line.len() - line.trim_start().len()];
    common = Some(match common {
      None => leading,
      Some(prev) => {
        let len = prev
          .as_bytes()
          .iter()
          .zip(leading.as_bytes())
          .take_while(|(a, b)| a == b)
          .count();
        &prev[..len]
      }
    });
  }
  let common = common.unwrap_or("");
  if common.is_empty() {
    return text.to_string();
  }
  text
    .split('\n')
    .map(|line| line.strip_prefix(common).unwrap_or(line))
    .collect::<Vec<_>>()
    .join("\n")
}
