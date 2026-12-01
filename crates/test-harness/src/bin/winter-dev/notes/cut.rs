//! `cargo dev notes cut <X.Y.Z>`: files the unreleased notes under a release and writes that
//! release's `CHANGELOG.md` section from them.
//!
//! Everything that can fail is done before the first write.

use super::{
    CHANGELOG, KINDS, NOTES, README, UNRELEASED, failures_except, frontmatter, is_stable_version,
    split,
};
use crate::checked;
use crate::tools::{self, Tool, explain_dprint};
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use std::fs;
use std::io::{ErrorKind, Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

const TITLE: &str = "# Changelog";
const NO_CHANGE: &str = "This release carries no user-visible change.";
const INSTALLING: &str = "### Installing\n\n\
    See [Install](https://github.com/c5xlabs/winter#install), including the one step a \
    browser-downloaded macOS archive needs before it runs.";
// A complete `git log` or formatted section; a longer one is refused, never truncated.
const OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;

/// Writes the release `version`. Nothing is committed or tagged.
pub fn cut(root: &Path, version: &str, cancel: &AtomicBool) -> Result<(), String> {
    if !is_stable_version(version) {
        return Err(format!(
            "notes: cut: `{version}` is not a stable version X.Y.Z"
        ));
    }
    // The section of the release being cut is what this run writes, so its absence is no fault.
    let failures = failures_except(root, Some(version));
    if !failures.is_empty() {
        return Err(failures
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let released = format!("{NOTES}/{version}");
    let unreleased = format!("{NOTES}/{UNRELEASED}");
    let mut notes = read_notes(root, &released)?;
    let arriving = read_notes(root, &unreleased)?;
    let moves: Vec<String> = arriving.iter().map(|n| n.file.clone()).collect();
    notes.extend(arriving);
    notes.sort_by(|a, b| a.id().cmp(b.id()));

    let changelog = match fs::read_to_string(root.join(CHANGELOG)) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(format!(
                "notes: {CHANGELOG}: cannot read the changelog: {e}"
            ));
        }
    };
    let section = section(version, &notes, &commits(root, version, cancel)?);
    let section = format_markdown(root, &section, cancel)?;
    let written = splice(&changelog, version, &section);

    if !moves.is_empty() {
        fs::create_dir_all(root.join(&released))
            .map_err(|e| format!("notes: {released}: cannot create the directory: {e}"))?;
    }
    for file in &moves {
        fs::rename(
            root.join(&unreleased).join(file),
            root.join(&released).join(file),
        )
        .map_err(|e| format!("notes: {unreleased}/{file}: cannot move the note: {e}"))?;
    }
    // `unreleased/` exists only while it holds a note.
    match fs::remove_dir(root.join(&unreleased)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(format!(
                "notes: {unreleased}: cannot remove the directory: {e}"
            ));
        }
        _ => (),
    }
    fs::write(root.join(CHANGELOG), written)
        .map_err(|e| format!("notes: {CHANGELOG}: cannot write the changelog: {e}"))
}

struct Note {
    file: String,
    kind: String,
    breaking: bool,
    body: String,
    upgrade: Option<String>,
}
impl Note {
    fn id(&self) -> &str {
        self.file.strip_suffix(".md").unwrap_or(&self.file)
    }
}

// The notes of a directory that validation has accepted; an absent directory holds none.
fn read_notes(root: &Path, dir: &str) -> Result<Vec<Note>, String> {
    let unreadable = |e: std::io::Error| format!("notes: {dir}: cannot read the directory: {e}");
    let entries = match fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(e)),
    };
    let mut notes = Vec::new();
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        let file = entry.file_name().to_string_lossy().into_owned();
        if file == README {
            continue;
        }
        let text = fs::read_to_string(entry.path())
            .map_err(|e| format!("notes: {dir}/{file}: cannot read the note: {e}"))?;
        let note = parse(file, &text.replace("\r\n", "\n"))
            .ok_or_else(|| format!("notes: {dir}: a note changed while it was read"))?;
        notes.push(note);
    }
    Ok(notes)
}

fn parse(file: String, text: &str) -> Option<Note> {
    let (lines, body) = split(text)?;
    let fields = frontmatter(&lines, &mut Vec::new());
    // Validation allows one heading, `## Upgrade`, so the first heading is it.
    let heading = Parser::new(body)
        .into_offset_iter()
        .find_map(|(event, range)| {
            matches!(event, Event::Start(Tag::Heading { .. })).then_some(range)
        });
    let (description, upgrade) = match heading {
        Some(range) => (&body[..range.start], Some(trim_blank(&body[range.end..]))),
        None => (body, None),
    };
    Some(Note {
        file,
        kind: fields.kind?.to_owned(),
        breaking: fields.breaking == Some("true"),
        body: trim_blank(description),
        upgrade,
    })
}

// Drops leading blank lines and trailing white space, keeping the first line's indentation.
fn trim_blank(text: &str) -> String {
    text.split_inclusive('\n')
        .skip_while(|line| line.trim().is_empty())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

struct Commit {
    sha: String,
    subject: String,
}

fn release_key(version: &str) -> Vec<(usize, &str)> {
    // The grammar forbids leading zeros, so a longer part is the larger number.
    version.split('.').map(|p| (p.len(), p)).collect()
}

// Variables that would point git away from the checkout it runs in.
const GIT_REDIRECTS: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
];

fn git(root: &Path, args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(root);
    for key in GIT_REDIRECTS {
        cmd.env_remove(key);
    }
    let output = checked(&mut cmd, cancel)?;
    read_whole(output.stdout_file(), "git output")
}

fn read_whole(file: std::io::Result<fs::File>, what: &str) -> Result<String, String> {
    let mut data = Vec::new();
    file.and_then(|f| f.take(OUTPUT_LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| format!("notes: cut: cannot read {what}: {e}"))?;
    if data.len() as u64 > OUTPUT_LIMIT {
        return Err(format!("notes: cut: {what} exceeds {OUTPUT_LIMIT} bytes"));
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

// The commits through `HEAD` that the newest stable tag below `version` does not reach. A
// stable tag sits on its release branch, so it need not be an ancestor of `HEAD`.
fn commits(root: &Path, version: &str, cancel: &AtomicBool) -> Result<Vec<Commit>, String> {
    let tags = git(root, &["tag", "--list", "--no-column", "v*"], cancel)?;
    let previous = tags
        .lines()
        .filter_map(|tag| tag.strip_prefix('v'))
        .filter(|v| is_stable_version(v) && release_key(v) < release_key(version))
        .max_by_key(|v| release_key(v));
    let range = previous.map_or_else(|| "HEAD".to_owned(), |v| format!("refs/tags/v{v}..HEAD"));
    let log = git(
        root,
        &[
            "log",
            "-z",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%h%x00%s",
            &range,
            "--",
        ],
        cancel,
    )?;
    let fields: Vec<_> = log.strip_suffix('\0').unwrap_or(&log).split('\0').collect();
    Ok(fields
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Commit {
            sha: pair[0].to_owned(),
            subject: pair[1].to_owned(),
        })
        .collect())
}

// A code span holding `text` literally, so none of it is read as Markdown or HTML.
fn code_span(text: &str) -> String {
    let text = text.replace(|c: char| c.is_control(), " ");
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let mut runs: Vec<usize> = text.split(|c| c != '`').map(str::len).collect();
    runs.sort_unstable();
    let mut fence = 1;
    while runs.binary_search(&fence).is_ok() {
        fence += 1;
    }
    let fence = "`".repeat(fence);
    // One space on each side is not part of the span's content.
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

fn list_item(body: &str) -> String {
    let mut item = String::new();
    for (i, line) in body.lines().enumerate() {
        if i > 0 {
            item.push('\n');
            if !line.is_empty() {
                item.push_str("  ");
            }
        } else {
            item.push_str("- ");
        }
        item.push_str(line);
    }
    item
}

fn section(version: &str, notes: &[Note], commits: &[Commit]) -> String {
    let mut blocks = vec![format!("## {version}")];
    let upgrades: Vec<&str> = [true, false]
        .into_iter()
        .flat_map(|breaking| notes.iter().filter(move |n| n.breaking == breaking))
        .filter_map(|n| n.upgrade.as_deref())
        .collect();
    if !upgrades.is_empty() {
        blocks.push("### Upgrade notes".into());
        // The comment keeps one note's list from merging with, and renumbering, the next one's.
        blocks.push(upgrades.join("\n\n<!-- -->\n\n"));
    }
    for kind in KINDS {
        let bodies: Vec<&str> = notes
            .iter()
            .filter(|n| n.kind == kind)
            .map(|n| n.body.as_str())
            .collect();
        if !bodies.is_empty() {
            let title = format!("{}{}", kind[..1].to_ascii_uppercase(), &kind[1..]);
            blocks.push(format!("### {title}"));
            // One item of several blocks makes the whole list loose, so every item is spaced.
            let loose = bodies.iter().any(|b| b.contains("\n\n"));
            let items: Vec<_> = bodies.into_iter().map(list_item).collect();
            blocks.push(items.join(if loose { "\n\n" } else { "\n" }));
        }
    }
    if notes.is_empty() {
        blocks.push(NO_CHANGE.into());
    }
    blocks.push(INSTALLING.into());
    blocks.push("<details><summary>Commits</summary>".into());
    if !commits.is_empty() {
        let list: Vec<_> = commits
            .iter()
            .map(|c| match code_span(&c.subject) {
                span if span.is_empty() => format!("- ({})", c.sha),
                span => format!("- {span} ({})", c.sha),
            })
            .collect();
        // Wrapping a subject could start a line with HTML, which would end its code span.
        blocks.push(format!("<!-- dprint-ignore -->\n{}", list.join("\n")));
    }
    blocks.push("</details>".into());
    blocks.join("\n\n") + "\n"
}

// The section as the repository's `dprint` gate would leave it.
fn format_markdown(root: &Path, markdown: &str, cancel: &AtomicBool) -> Result<String, String> {
    let tool = tools::preflight(root, Tool::Dprint, cancel)?;
    let unstaged = |e: std::io::Error| format!("notes: cut: cannot stage the section: {e}");
    let mut input = tempfile::tempfile().map_err(unstaged)?;
    input.write_all(markdown.as_bytes()).map_err(unstaged)?;
    input.rewind().map_err(unstaged)?;
    let mut cmd = tools::dprint(root, &tool, "fmt");
    cmd.args(["--stdin", CHANGELOG]).stdin(Stdio::from(input));
    let output = explain_dprint(checked(&mut cmd, cancel))?;
    let formatted = read_whole(output.stdout_file(), "the formatted section")?;
    Ok(format!("{}\n", formatted.trim_end()))
}

struct Heading {
    start: usize,
    level: HeadingLevel,
    text: String,
}

// The level one and two headings that are not nested in a list or a block quote.
fn headings(markdown: &str) -> Vec<Heading> {
    let mut found: Vec<Heading> = Vec::new();
    let mut containers = 0usize;
    let mut open = false;
    for (event, range) in Parser::new(markdown).into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote(_) | Tag::List(_)) => containers += 1,
            Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_)) => {
                containers = containers.saturating_sub(1);
            }
            Event::Start(Tag::Heading { level, .. })
                if containers == 0 && level <= HeadingLevel::H2 =>
            {
                open = true;
                found.push(Heading {
                    start: range.start,
                    level,
                    text: String::new(),
                });
            }
            Event::End(TagEnd::Heading(_)) => open = false,
            Event::Text(text) | Event::Code(text) if open => {
                if let Some(heading) = found.last_mut() {
                    heading.text.push_str(&text);
                }
            }
            _ => (),
        }
    }
    found
}

// Replaces the section of `version`, or inserts it so the newest release stays first. Every
// byte of the other sections is kept.
fn splice(changelog: &str, version: &str, section: &str) -> String {
    if changelog.trim().is_empty() {
        return format!("{TITLE}\n\n{section}");
    }
    let headings = headings(changelog);
    let release = |h: &Heading| h.level == HeadingLevel::H2 && is_stable_version(&h.text);
    let existing = headings
        .iter()
        .position(|h| h.level == HeadingLevel::H2 && h.text == version);
    let (start, end) = if let Some(i) = existing {
        let end = headings.get(i + 1).map_or(changelog.len(), |h| h.start);
        (headings[i].start, end)
    } else if let Some(older) = headings
        .iter()
        .find(|h| release(h) && release_key(&h.text) < release_key(version))
    {
        (older.start, older.start)
    } else {
        return format!("{}\n\n{section}", changelog.trim_end());
    };
    let separator = if end < changelog.len() { "\n" } else { "" };
    format!(
        "{}{section}{separator}{}",
        &changelog[..start],
        &changelog[end..]
    )
}

#[cfg(test)]
mod tests;
