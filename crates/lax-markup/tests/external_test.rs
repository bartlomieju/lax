use std::path::Path;

use dprint_core::configuration::GlobalConfiguration;
use lax_markup::configuration::resolve_config;
use lax_markup::format_text_with_external;

fn config() -> lax_markup::configuration::Configuration {
  resolve_config(Default::default(), &GlobalConfiguration::default()).config
}

#[test]
fn formats_embedded_blocks() {
  let input = "<html>\n<head>\n<style lang=\"scss\">\n.a{color:red}\n</style>\n<script type=\"module\">\nconst x=1\n</script>\n</head>\n</html>\n";
  let external = |lang: &str, text: &str, _width: u32| Ok(Some(format!("/* {} */\n{}", lang, text.trim())));
  let result = format_text_with_external(Path::new("a.html"), input, &config(), &external)
    .unwrap()
    .unwrap();
  let expected = "<html>\n  <head>\n    <style lang=\"scss\">\n    /* scss */\n    .a{color:red}\n    </style>\n    <script type=\"module\">\n    /* module */\n    const x=1\n    </script>\n  </head>\n</html>\n";
  assert_eq!(result, expected);
}

#[test]
fn formats_embedded_script_with_unaligned_source_indent() {
  let input = "Hello\n   <script>const total=1+2;</script>\nBye\n";
  let external = |lang: &str, text: &str, _: u32| {
    assert_eq!(lang, "js");
    assert_eq!(text, "const total=1+2;");
    Ok(Some("const total = 1 + 2;\n".to_string()))
  };
  let mut options = config();
  options.indent_width = 2;
  let result = format_text_with_external(Path::new("a.html"), input, &options, &external)
    .unwrap()
    .unwrap();
  assert!(result.contains("const total = 1 + 2;"));
}

#[test]
fn keeps_embedded_literal_whitespace_in_indented_text_flow() {
  let input = "Intro\n  <script>const note = `first\nsecond`;</script>\nEnd\n";
  let external = |_: &str, text: &str, _: u32| Ok(Some(text.to_string()));
  let mut options = config();
  options.indent_width = 2;
  let result = format_text_with_external(Path::new("a.html"), input, &options, &external)
    .unwrap()
    .unwrap();
  assert_eq!(
    result,
    "Intro\n  <script>\nconst note = `first\nsecond`;\n  </script>\nEnd\n"
  );
}

#[test]
fn external_decline_keeps_contents_verbatim() {
  let input = "<div>\n<style>\n  .a{}\n</style>\n</div>\n";
  let external = |_: &str, _: &str, _: u32| Ok(None);
  let result = format_text_with_external(Path::new("a.html"), input, &config(), &external).unwrap();
  assert_eq!(result.unwrap(), "<div>\n  <style>\n  .a{}\n</style>\n</div>\n");
}

#[test]
fn external_error_propagates() {
  let input = "<style>\nbad
</style>\n";
  let external = |_: &str, _: &str, _: u32| anyhow::bail!("syntax error at line 1");
  let result = format_text_with_external(Path::new("a.html"), input, &config(), &external);
  assert!(result.is_err());
  assert!(result.unwrap_err().to_string().contains("syntax error"));
}

#[test]
fn pre_is_never_sent_to_the_external_formatter() {
  let input = "<div>\n<pre>\n  keep   me\n</pre>\n</div>\n";
  let external = |_: &str, _: &str, _: u32| Ok(Some("CLOBBERED".to_string()));
  let result = format_text_with_external(Path::new("a.html"), input, &config(), &external)
    .unwrap()
    .unwrap();
  assert!(result.contains("keep   me"));
  assert!(!result.contains("CLOBBERED"));
}

#[test]
fn astro_frontmatter_is_formatted_as_typescript() {
  let input = "  ---\n// foo\n---\n<html></html>\n";
  let external = |lang: &str, text: &str, _: u32| {
    assert_eq!(lang, "ts");
    Ok(Some(format!("{}\n", text.trim())))
  };
  let result = format_text_with_external(Path::new("file.astro"), input, &config(), &external)
    .unwrap()
    .unwrap();
  assert_eq!(result, "---\n// foo\n---\n<html></html>\n");
}

#[test]
fn astro_without_frontmatter_formats_normally() {
  let input = "<html>\n<body></body>\n</html>\n";
  let external = |_: &str, _: &str, _: u32| Ok(None);
  let result = format_text_with_external(Path::new("file.astro"), input, &config(), &external).unwrap();
  assert_eq!(result.unwrap(), "<html>\n  <body></body>\n</html>\n");
}

// Simulates a JavaScript formatter: spaces binary operators and appends the
// statement semicolon and trailing newline that a real formatter would.
fn js_like(lang: &str, text: &str, _: u32) -> anyhow::Result<Option<String>> {
  assert_eq!(lang, "ts");
  let spaced = text.replace(" + ", "+").replace('+', " + ");
  Ok(Some(format!("{};\n", spaced)))
}

#[test]
fn interpolation_expressions_are_formatted() {
  let input = "<p>{{a+b}}</p>\n";
  let result = format_text_with_external(Path::new("file.vue"), input, &config(), &js_like)
    .unwrap()
    .unwrap();
  assert_eq!(result, "<p>{{ a + b }}</p>\n");
}

#[test]
fn interpolation_braces_are_normalized() {
  let input = "<p>{{user.name}} and {{ a+b }}</p>\n";
  let result = format_text_with_external(Path::new("file.vue"), input, &config(), &js_like)
    .unwrap()
    .unwrap();
  assert_eq!(result, "<p>{{ user.name }} and {{ a + b }}</p>\n");
}

#[test]
fn non_js_interpolations_are_left_verbatim() {
  // the formatter rejects non-JavaScript interpolations; they must survive and
  // must not fail the whole format
  let input = "<ul>{{#each items}}<li>{{ item|upper }}</li>{{/each}}</ul>\n";
  let external = |_: &str, expr: &str, _: u32| {
    if expr.contains('#') || expr.contains('/') || expr.contains('|') {
      anyhow::bail!("not valid javascript")
    } else {
      Ok(Some(format!("{};\n", expr)))
    }
  };
  let result = format_text_with_external(Path::new("file.html"), input, &config(), &external).unwrap();
  let out = result.unwrap_or_else(|| input.to_string());
  assert!(out.contains("{{#each items}}"));
  assert!(out.contains("{{ item|upper }}"));
  assert!(out.contains("{{/each}}"));
}

#[test]
fn mustache_sigil_tags_are_left_verbatim_even_when_formatter_accepts_them() {
  // A permissive JS formatter reads `#emphasize` as a private-name reference and
  // would space it to `{{ #emphasize }}`. Section/partial/close tags are mustache
  // control structures, not expressions, and must stay exactly as written so the
  // open form (`{{#emphasize}}`) stays symmetric with the close (`{{/emphasize}}`).
  let input = "<p>{{#emphasize}}{{string}}{{/emphasize}}{{.}}{{> partial}}</p>\n";
  let external = |_: &str, expr: &str, _: u32| Ok(Some(format!("{};\n", expr)));
  let result = format_text_with_external(Path::new("file.html"), input, &config(), &external)
    .unwrap()
    .unwrap();
  // sigil tags untouched, plain variable normalized to spaced form
  assert_eq!(
    result,
    "<p>{{#emphasize}}{{ string }}{{/emphasize}}{{.}}{{> partial}}</p>\n"
  );
}

#[test]
fn triple_brace_raw_interpolations_are_left_verbatim() {
  let input = "<p>{{{ raw_html }}}</p>\n";
  let external = |_: &str, _: &str, _: u32| Ok(Some("CLOBBERED;\n".to_string()));
  let result = format_text_with_external(Path::new("file.html"), input, &config(), &external).unwrap();
  // unchanged, so format_text_with_external returns None
  assert!(result.is_none() || result.unwrap().contains("{{{ raw_html }}}"));
}
