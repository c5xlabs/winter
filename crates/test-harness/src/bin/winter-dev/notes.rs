//! The change notes under `changes/`: `cargo dev notes check` validates them, `cargo dev notes
//! cut` assembles them into a release, and `cargo dev notes owed` (in its own module) finds the
//! notes a range of commits owes.
//!
//! The note format is documented for contributors in `changes/README.md`.

mod cut;
pub use cut::cut;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, LinkType, Parser, Tag, TagEnd};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;
use winter_platform::Version;

mod owed;
pub use owed::owed;

const NOTES: &str = "changes";
const README: &str = "README.md";
const UNRELEASED: &str = "unreleased";
const CHANGELOG: &str = "CHANGELOG.md";
const ID_LIMIT: usize = 60;
const KINDS: [&str; 6] = [
    "added",
    "changed",
    "deprecated",
    "removed",
    "fixed",
    "security",
];
const UPGRADE: &str = "Upgrade";

/// One broken rule. `path` is relative to the checkout root.
struct Failure {
    path: String,
    rule: String,
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "notes: {}: {}", self.path, self.rule)
    }
}

/// Validates every file under `changes/` and the `CHANGELOG.md` section of each released
/// directory. The error holds one line per failure.
pub fn check(root: &Path) -> Result<(), String> {
    let failures = failures(root);
    if failures.is_empty() {
        return Ok(());
    }
    Err(failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n"))
}

#[derive(Default)]
struct Report(Vec<Failure>);
impl Report {
    fn add(&mut self, path: &str, rule: impl Into<String>) {
        self.0.push(Failure {
            path: path.to_owned(),
            rule: rule.into(),
        });
    }
}

/// An entry of a directory, never following a symlink.
struct Entry {
    name: String,
    path: String,
    kind: fs::FileType,
}

// Sorted by name, so failures are reported in a stable order.
fn entries(root: &Path, dir: &str, report: &mut Report) -> Vec<Entry> {
    let mut found = Vec::new();
    let read = fs::read_dir(root.join(dir)).and_then(|entries| {
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            found.push(Entry {
                path: format!("{dir}/{name}"),
                kind: entry.file_type()?,
                name,
            });
        }
        Ok(())
    });
    if let Err(e) = read {
        report.add(dir, format!("cannot read the directory: {e}"));
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

fn failures(root: &Path) -> Vec<Failure> {
    failures_except(root, None)
}

/// Every failure, not asking for the `CHANGELOG.md` section of the release `cutting`.
fn failures_except(root: &Path, cutting: Option<&str>) -> Vec<Failure> {
    let mut report = Report::default();
    match fs::symlink_metadata(root.join(NOTES)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return report.0,
        Err(e) => report.add(NOTES, format!("cannot read the directory: {e}")),
        Ok(m) if !m.is_dir() => report.add(NOTES, "not a directory"),
        Ok(_) => walk(root, cutting, &mut report),
    }
    report.0
}

fn walk(root: &Path, cutting: Option<&str>, report: &mut Report) {
    let mut ids = BTreeMap::new();
    let mut released = Vec::new();
    for entry in entries(root, NOTES, report) {
        if entry.kind.is_dir() && (entry.name == UNRELEASED || is_stable_version(&entry.name)) {
            for note in entries(root, &entry.path, report) {
                check_file(root, &note, &mut ids, report);
            }
            if entry.name != UNRELEASED && Some(entry.name.as_str()) != cutting {
                released.push(entry);
            }
        } else if entry.kind.is_dir() {
            outside(root, &entry.path, report);
        } else if !(entry.kind.is_file() && entry.name == README) {
            report.add(&entry.path, OUTSIDE);
        }
    }
    check_sections(root, &released, report);
}

const OUTSIDE: &str =
    "only README.md, unreleased/<id>.md and <X.Y.Z>/<id>.md belong under changes/";

// Names every file of a directory that holds no notes.
fn outside(root: &Path, dir: &str, report: &mut Report) {
    for entry in entries(root, dir, report) {
        if entry.kind.is_dir() {
            outside(root, &entry.path, report);
        } else {
            report.add(&entry.path, OUTSIDE);
        }
    }
}

fn check_file(root: &Path, file: &Entry, ids: &mut BTreeMap<String, String>, report: &mut Report) {
    if file.kind.is_dir() {
        return outside(root, &file.path, report);
    }
    let Some(id) = file
        .name
        .strip_suffix(".md")
        .filter(|_| file.kind.is_file())
    else {
        return report.add(&file.path, OUTSIDE);
    };
    if !is_id(id) {
        report.add(&file.path, "id must match ^[a-z0-9]+(-[a-z0-9]+)*$");
    }
    if id.len() > ID_LIMIT {
        report.add(
            &file.path,
            format!("id is longer than {ID_LIMIT} characters"),
        );
    }
    if let Some(first) = ids.get(id) {
        report.add(&file.path, format!("id repeats {first}"));
    } else {
        ids.insert(id.to_owned(), file.path.clone());
    }
    match fs::read_to_string(root.join(&file.path)) {
        Ok(text) => {
            for rule in note_rules(&text) {
                report.add(&file.path, rule);
            }
        }
        Err(e) => report.add(&file.path, format!("cannot read the note: {e}")),
    }
}

fn is_id(id: &str) -> bool {
    id.split('-').all(|word| {
        !word.is_empty()
            && word
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

// A release version without a prerelease part, which the grammar introduces with `-`.
fn is_stable_version(name: &str) -> bool {
    Version::parse(name).is_ok() && !name.contains('-')
}

#[derive(Default)]
struct Frontmatter<'a> {
    kind: Option<&'a str>,
    breaking: Option<&'a str>,
}

/// Splits a note into its frontmatter lines and its body.
fn split(text: &str) -> Option<(Vec<&str>, &str)> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end() != "---" {
        return None;
    }
    let mut offset = first.len();
    let mut fields = Vec::new();
    for line in lines {
        offset += line.len();
        if line.trim_end() == "---" {
            return Some((fields, &text[offset..]));
        }
        fields.push(line.trim_end());
    }
    None
}

// The two scalar fields of a note, one `name: value` per line with optional `#` comments.
fn frontmatter<'a>(lines: &[&'a str], rules: &mut Vec<String>) -> Frontmatter<'a> {
    let mut fields = Frontmatter::default();
    for line in lines {
        if line.is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let content = line.split_once(" #").map_or(*line, |(c, _)| c).trim_end();
        let Some((name, value)) = content.split_once(':').filter(|(name, value)| {
            !name.starts_with(char::is_whitespace)
                && (value.is_empty() || value.starts_with(char::is_whitespace))
        }) else {
            rules.push(format!("invalid frontmatter line `{line}`"));
            continue;
        };
        let slot = match name {
            "kind" => &mut fields.kind,
            "breaking" => &mut fields.breaking,
            _ => {
                rules.push(format!("unknown frontmatter field `{name}`"));
                continue;
            }
        };
        if slot.replace(value.trim()).is_some() {
            rules.push(format!("repeated frontmatter field `{name}`"));
        }
    }
    fields
}

/// Every rule the text of one note breaks.
fn note_rules(text: &str) -> Vec<String> {
    let Some((lines, body)) = split(text) else {
        return vec!["missing frontmatter between `---` lines".into()];
    };
    let mut rules = Vec::new();
    let fields = frontmatter(&lines, &mut rules);
    let kind = fields.kind.filter(|k| !k.is_empty());
    match kind {
        None => rules.push("missing `kind`".into()),
        Some(k) if !KINDS.contains(&k) => {
            rules.push(format!("`kind` must be one of {}", KINDS.join(", ")));
        }
        Some(_) => (),
    }
    let breaking = match fields.breaking {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            rules.push("`breaking` must be true or false".into());
            false
        }
    };
    if breaking && !matches!(kind, Some("changed" | "removed")) {
        rules.push("`breaking: true` is only allowed on changed or removed".into());
    }
    for tag in html_headings(body) {
        rules.push(format!(
            "HTML heading `<{tag}>` is not allowed; the only heading is one `## {UPGRADE}`"
        ));
    }
    rules.extend(copy_rules(body));
    let body = Body::parse(body);
    if !body.description {
        rules.push("empty body".into());
    }
    for heading in &body.other_headings {
        rules.push(format!(
            "heading `{heading}` is not allowed; the only heading is one `## {UPGRADE}`"
        ));
    }
    match body.upgrade {
        None if breaking || kind == Some("removed") => rules.push(format!(
            "missing `## {UPGRADE}`, required on a breaking or removed note"
        )),
        Some(false) => rules.push(format!("empty `## {UPGRADE}` section")),
        _ => (),
    }
    rules
}

struct Heading {
    level: HeadingLevel,
    text: String,
    /// Not nested in a list or a block quote.
    top: bool,
}

/// The headings of a Markdown document, and which of the text between them is not blank.
fn outline(markdown: &str) -> (bool, Vec<(Heading, bool)>) {
    let mut preamble = false;
    let mut sections: Vec<(Heading, bool)> = Vec::new();
    let mut open = false;
    let mut containers = 0usize;
    for event in Parser::new(markdown) {
        match event {
            Event::Start(Tag::BlockQuote(_) | Tag::List(_)) => containers += 1,
            Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_)) => {
                containers = containers.saturating_sub(1);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                open = true;
                sections.push((
                    Heading {
                        level,
                        text: String::new(),
                        top: containers == 0,
                    },
                    false,
                ));
            }
            Event::End(TagEnd::Heading(_)) => open = false,
            Event::Text(text) | Event::Code(text) => match sections.last_mut() {
                Some((heading, _)) if open => heading.text.push_str(&text),
                Some((_, content)) => *content |= !text.trim().is_empty(),
                None => preamble |= !text.trim().is_empty(),
            },
            Event::SoftBreak | Event::HardBreak if open => {
                if let Some((heading, _)) = sections.last_mut() {
                    heading.text.push(' ');
                }
            }
            _ => (),
        }
    }
    (preamble, sections)
}

/// The `<h1>` to `<h6>` tags in a Markdown document's raw HTML, outside comments.
fn html_headings(markdown: &str) -> Vec<String> {
    let html: String = Parser::new(markdown)
        .filter_map(|event| match event {
            Event::Html(html) | Event::InlineHtml(html) => Some(html.into_string()),
            _ => None,
        })
        .collect();
    let mut rest = html.to_ascii_lowercase();
    while let Some(start) = rest.find("<!--") {
        let end = rest[start + 2..]
            .find("-->")
            .map_or(rest.len(), |i| start + 2 + i + 3);
        rest.replace_range(start..end, " ");
    }
    rest.split('<')
        .skip(1)
        .filter_map(|tag| {
            let name = tag
                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .next()?;
            matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6").then(|| name.to_owned())
        })
        .collect()
}

/// The rules that keep a body valid once `cut` copies it into `CHANGELOG.md`, as a list item
/// beside the other notes.
fn copy_rules(markdown: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let parser = Parser::new(markdown);
    let mut definitions: Vec<_> = parser
        .reference_definitions()
        .iter()
        .map(|(label, _)| label.to_owned())
        .collect();
    definitions.sort();
    for label in definitions {
        rules.push(format!(
            "link reference definition `[{label}]` is not allowed; write the link inline"
        ));
    }
    let mut first = true;
    for event in parser {
        match &event {
            Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) | Event::Html(_) => {
                continue;
            }
            Event::Start(Tag::List(_)) if first => {
                rules.push("the body must not open with a list".into());
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)) => {
                rules.push("indented code block is not allowed; fence it".into());
            }
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    ..
                },
            ) if *link_type != LinkType::Email && !has_scheme(dest_url) => {
                rules.push(format!(
                    "relative link `{dest_url}` is not allowed; use a full URL"
                ));
            }
            _ => (),
        }
        first = false;
    }
    rules
}

fn has_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

struct Body {
    description: bool,
    /// Whether the `## Upgrade` section is present, and then whether it says anything.
    upgrade: Option<bool>,
    other_headings: Vec<String>,
}
impl Body {
    fn parse(markdown: &str) -> Self {
        let (description, sections) = outline(markdown);
        let mut body = Body {
            description,
            upgrade: None,
            other_headings: Vec::new(),
        };
        for (heading, content) in sections {
            let is_upgrade =
                heading.top && heading.level == HeadingLevel::H2 && heading.text == UPGRADE;
            if is_upgrade && body.upgrade.is_none() {
                body.upgrade = Some(content);
            } else {
                body.other_headings.push(heading.text);
            }
        }
        body
    }
}

fn check_sections(root: &Path, released: &[Entry], report: &mut Report) {
    if released.is_empty() {
        return;
    }
    let changelog = match fs::read_to_string(root.join(CHANGELOG)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return report.add(CHANGELOG, format!("cannot read the changelog: {e}")),
    };
    let (_, sections) = outline(&changelog);
    for dir in released {
        let present = sections.iter().any(|(heading, _)| {
            heading.top && heading.level == HeadingLevel::H2 && heading.text == dir.name
        });
        if !present {
            report.add(
                &dir.path,
                format!("no `## {}` section in {CHANGELOG}", dir.name),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::scratch;

    const PLAIN: &str = "---\nkind: added\n---\n\n`winter sample` is new.\n";
    const UPGRADED: &str =
        "---\nkind: removed\n---\n\n`--old` is gone.\n\n## Upgrade\n\nUse `--new`.\n";

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = scratch();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }
    fn lines(files: &[(&str, &str)]) -> Vec<String> {
        failures(tree(files).path())
            .iter()
            .map(ToString::to_string)
            .collect()
    }
    // The one line a single note under `changes/unreleased/` produces.
    fn rejected(text: &str, rule: &str) {
        let lines = lines(&[("changes/unreleased/a-note.md", text)]);
        assert_eq!(lines.len(), 1, "{text:?}: {lines:?}");
        assert!(
            lines[0].starts_with("notes: changes/unreleased/a-note.md: ")
                && lines[0].contains(rule),
            "{text:?}: {lines:?}"
        );
    }
    fn note(front: &str, body: &str) -> String {
        format!("---\n{front}\n---\n\n{body}\n")
    }

    #[test]
    fn a_note_of_each_kind_is_accepted() {
        for kind in KINDS {
            let upgrade = if kind == "removed" {
                "\n\n## Upgrade\n\nDo this."
            } else {
                ""
            };
            let text = note(&format!("kind: {kind}"), &format!("Something.{upgrade}"));
            assert_eq!(note_rules(&text), Vec::<String>::new(), "{kind}");
        }
    }

    #[test]
    fn breaking_and_removed_notes_with_an_upgrade_are_accepted() {
        let breaking = note(
            "# comment\nkind: changed        # required\nbreaking: true       # optional",
            "Something.\n\n## Upgrade\n\n```sh\n# not a heading\n```",
        );
        assert_eq!(note_rules(&breaking), Vec::<String>::new());
        assert_eq!(note_rules(UPGRADED), Vec::<String>::new());
        let breaking_removal = UPGRADED.replace("kind: removed", "kind: removed\nbreaking: true");
        assert_eq!(note_rules(&breaking_removal), Vec::<String>::new());
        assert_eq!(
            note_rules(&UPGRADED.replace('\n', "\r\n")),
            Vec::<String>::new()
        );
        assert_eq!(
            note_rules(&note(
                "kind: added\nbreaking: false",
                "#12 is not a heading."
            )),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_tree_without_unreleased_notes_is_accepted() {
        assert_eq!(lines(&[]), Vec::<String>::new());
        assert_eq!(
            lines(&[("changes/README.md", "# Notes\n")]),
            Vec::<String>::new()
        );
        assert_eq!(
            lines(&[
                ("changes/README.md", "# Notes\n"),
                ("changes/0.1.0/first.md", PLAIN),
                ("changes/10.0.12/second.md", UPGRADED),
                ("CHANGELOG.md", "## 10.0.12\n\n- x\n\n## 0.1.0\n\n- y\n"),
            ]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn ids_are_checked() {
        for stem in [
            "Upper",
            "under_score",
            "-lead",
            "trail-",
            "two--dashes",
            "a.b",
            "",
        ] {
            let path = format!("changes/unreleased/{stem}.md");
            assert_eq!(
                lines(&[(&path, PLAIN)]),
                [format!(
                    "notes: {path}: id must match ^[a-z0-9]+(-[a-z0-9]+)*$"
                )],
            );
        }
        let longest = format!("changes/unreleased/{}.md", "a".repeat(60));
        assert_eq!(lines(&[(&longest, PLAIN)]), Vec::<String>::new());
        let long = format!("changes/unreleased/{}.md", "a".repeat(61));
        assert_eq!(
            lines(&[(&long, PLAIN)]),
            [format!("notes: {long}: id is longer than 60 characters")]
        );
        assert_eq!(
            lines(&[
                ("changes/0.1.0/same.md", PLAIN),
                ("changes/unreleased/same.md", PLAIN),
                ("CHANGELOG.md", "## 0.1.0\n"),
            ]),
            ["notes: changes/unreleased/same.md: id repeats changes/0.1.0/same.md"]
        );
    }

    #[test]
    fn frontmatter_faults_are_rejected() {
        rejected(&note("breaking: false", "Text."), "missing `kind`");
        rejected(&note("kind:", "Text."), "missing `kind`");
        rejected(&note("kind: improved", "Text."), "`kind` must be one of");
        rejected(
            &note("kind: added\nscope: cli", "Text."),
            "unknown frontmatter field `scope`",
        );
        rejected(
            &note("kind: added\nkind: fixed", "Text."),
            "repeated frontmatter field `kind`",
        );
        rejected(
            &note("kind: added\n  nested: x", "Text."),
            "invalid frontmatter line",
        );
        rejected(
            &note("kind: changed\nbreaking: yes", "Text."),
            "`breaking` must be true or false",
        );
        rejected(
            &note(
                "kind: added\nbreaking: true",
                "Text.\n\n## Upgrade\n\nDo this.",
            ),
            "`breaking: true` is only allowed on changed or removed",
        );
        rejected("Text.\n", "missing frontmatter");
        rejected("---\nkind: added\n\nText.\n", "missing frontmatter");
    }

    #[test]
    fn body_faults_are_rejected() {
        for front in ["kind: changed\nbreaking: true", "kind: removed"] {
            rejected(&note(front, "Text."), "missing `## Upgrade`");
        }
        for body in [
            "Text.\n\n## Details\n\nMore.",
            "Text.\n\n### Upgrade\n\nMore.",
            "# Title\n\nText.",
            "Text.\n\nDetails\n-------\n\nMore.",
            "Text.\n\n> ## Upgrade\n>\n> More.",
            "Text.\n\n## Upgrade\n\nOne.\n\n## Upgrade\n\nTwo.",
        ] {
            let rules = note_rules(&note("kind: added", body));
            assert!(
                rules.iter().any(|r| r.contains("is not allowed")),
                "{body:?}: {rules:?}"
            );
        }
        rejected(
            &note("kind: added", "Text.\n\n## Details\n\nMore."),
            "heading `Details` is not allowed",
        );
        for body in [
            "Text.\n\n<h2>Details</h2>",
            "Text with <H2 id=\"x\">inline</H2>.",
            "Text.\n\n<div>\n<h2\nclass=\"x\">Details</h2>\n</div>",
            "Text.\n\n<!-- a --> <h2>Details</h2>",
        ] {
            rejected(&note("kind: added", body), "HTML heading `<h2>`");
        }
        for body in [
            "Text.\n\n<!-- <h2>later</h2> -->",
            "Text names `<h2>`.",
            "Text.\n\n```html\n<h2>x</h2>\n```",
            "Text.\n\n<hr>",
        ] {
            assert_eq!(
                note_rules(&note("kind: added", body)),
                Vec::<String>::new(),
                "{body:?}"
            );
        }
        for split in ["Up\ngrade\n---", "Up\\\ngrade\n---"] {
            let rules = note_rules(&note("kind: removed", &format!("Text.\n\n{split}\n\nDo.")));
            assert!(
                rules.iter().any(|r| r.contains("heading `Up grade`")),
                "{split:?}: {rules:?}"
            );
        }
        for body in ["", "  \n", "<!-- later -->"] {
            rejected(&note("kind: added", body), "empty body");
        }
        rejected(&note("kind: added", "## Upgrade\n\nDo this."), "empty body");
        rejected(
            &note("kind: removed", "Text.\n\n## Upgrade"),
            "empty `## Upgrade` section",
        );
    }

    #[test]
    fn bodies_that_would_break_the_changelog_are_rejected() {
        for (body, rule) in [
            ("- one\n- two", "must not open with a list"),
            ("1. one", "must not open with a list"),
            ("<!-- c -->\n\n- one", "must not open with a list"),
            ("Text.\n\n    indented", "indented code block"),
            ("See [it](../README.md).", "relative link `../README.md`"),
            ("See [it](#installing).", "relative link `#installing`"),
            ("See ![it](a.png).", "relative link `a.png`"),
            (
                "Text.\n\n[g]: https://example.invalid",
                "link reference definition `[g]`",
            ),
        ] {
            rejected(&note("kind: added", body), rule);
        }
        for body in [
            "Text:\n\n- one\n- two",
            "```sh\nx\n```",
            "See [it](https://example.invalid/a), <https://example.invalid>, <a@example.invalid>.",
            "Text.\n\n## Upgrade\n\n1. one\n2. two",
        ] {
            assert_eq!(
                note_rules(&note("kind: added", body)),
                Vec::<String>::new(),
                "{body:?}"
            );
        }
    }

    #[test]
    fn files_outside_the_note_directories_are_rejected() {
        for path in [
            "changes/stray.md",
            "changes/.gitkeep",
            "changes/unreleased/note.txt",
            "changes/unreleased/README",
            "changes/unreleased/nested/note.md",
            "changes/next/note.md",
            "changes/next/deeper/note.md",
            "changes/0.1.0-rc.1/note.md",
            "changes/01.0.0/note.md",
            "changes/v0.1.0/note.md",
        ] {
            assert_eq!(
                lines(&[(path, PLAIN)]),
                [format!("notes: {path}: {OUTSIDE}")],
            );
        }
        let dir = tree(&[("elsewhere.md", PLAIN), ("changes/README.md", "# Notes\n")]);
        fs::create_dir_all(dir.path().join("changes/unreleased")).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("elsewhere.md"),
            dir.path().join("changes/unreleased/linked.md"),
        )
        .unwrap();
        assert_eq!(failures(dir.path()).len(), 1);
        assert_eq!(
            lines(&[("changes", "text")]),
            ["notes: changes: not a directory"]
        );
    }

    #[test]
    fn a_released_directory_needs_its_changelog_section() {
        let expected = ["notes: changes/0.1.0: no `## 0.1.0` section in CHANGELOG.md"];
        assert_eq!(lines(&[("changes/0.1.0/first.md", PLAIN)]), expected);
        for changelog in [
            "## 0.2.0\n",
            "### 0.1.0\n",
            "## 0.1.0-rc.1\n",
            "```md\n## 0.1.0\n```\n",
            "> ## 0.1.0\n",
            "- ## 0.1.0\n",
        ] {
            assert_eq!(
                lines(&[
                    ("changes/0.1.0/first.md", PLAIN),
                    ("CHANGELOG.md", changelog),
                ]),
                expected,
                "{changelog:?}"
            );
        }
    }

    #[test]
    fn check_reports_one_line_per_failure() {
        let dir = tree(&[
            ("changes/stray.md", PLAIN),
            ("changes/unreleased/bad.md", "---\nkind: added\n---\n"),
        ]);
        assert_eq!(
            check(dir.path()).unwrap_err(),
            format!(
                "notes: changes/stray.md: {OUTSIDE}\nnotes: changes/unreleased/bad.md: empty body"
            )
        );
        assert_eq!(check(tree(&[]).path()), Ok(()));
    }
}
