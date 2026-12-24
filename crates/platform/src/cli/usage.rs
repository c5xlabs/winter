//! Usage errors in the one form every launcher command shares:
//!
//! ```text
//! error: unknown command 'wrkspace'
//! tip: did you mean 'workspace'?
//! Usage: winter [OPTIONS] <COMMAND> [ARG]...
//! For help, run 'winter --help'.
//! ```
//!
//! clap's own rendering is never shown: its errors are read for their kind and context only.

use std::error::Error as _;

use clap::Command;
use clap::error::{ContextKind, ContextValue, ErrorKind};

use super::UsageError;

/// The most names a `tip:` offers.
const MAX_TIPS: usize = 3;

/// Renders a usage error of the root, or of its registered subcommand `sub`, with up to three
/// suggestions. A suggestion is only printed, never run.
pub(super) fn usage_error(
    command: &mut Command,
    sub: Option<&str>,
    message: &str,
    tips: &[String],
) -> UsageError {
    let (usage, help) = usage_of(command, sub);
    let mut text = format!("error: {message}\n");
    if !tips.is_empty() {
        text.push_str(&format!("tip: did you mean {}?\n", alternatives(tips)));
    }
    text.push_str(&format!("{usage}\nFor help, run '{help}'.\n"));
    UsageError(text)
}

/// The usage line and the help command of the root or of its subcommand `sub`.
fn usage_of(command: &mut Command, sub: Option<&str>) -> (String, String) {
    // Building names a subcommand `winter <name>` in its usage line.
    command.build();
    let target = match sub.and_then(|name| command.find_subcommand_mut(name)) {
        Some(sub) => sub,
        None => command,
    };
    let usage = target.render_usage().to_string();
    let path = target
        .get_bin_name()
        .unwrap_or_else(|| target.get_name())
        .to_owned();
    (usage.trim_end().to_owned(), format!("{path} --help"))
}

/// `'a'`, `'a' or 'b'`, `'a', 'b' or 'c'`.
fn alternatives(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("'{name}'")).collect();
    match quoted.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// The candidates close to `input`, nearest first, at most three. Whole spellings are compared,
/// dashes included, and a name of one or two letters has nothing close: `-x` suggests nothing.
pub(super) fn close<'a>(input: &str, candidates: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let limit = match input.trim_start_matches('-').chars().count() {
        0..=2 => 0,
        3 | 4 => 1,
        _ => 2,
    };
    let mut scored: Vec<(usize, &str)> = candidates
        .into_iter()
        .filter(|candidate| *candidate != input)
        .filter_map(|candidate| {
            let distance = distance(input, candidate);
            (distance <= limit).then_some((distance, candidate))
        })
        .collect();
    scored.sort_by_key(|(distance, _)| *distance);
    let mut names: Vec<String> = Vec::new();
    for (_, name) in scored {
        if !names.iter().any(|seen| seen == name) {
            names.push(name.to_owned());
        }
    }
    names.truncate(MAX_TIPS);
    names
}

/// The optimal string alignment distance: insertions, deletions, substitutions and swaps of
/// adjacent characters each count one.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

/// The long and short options of the root or of its subcommand `sub`, `--help` included.
fn options(command: &Command, sub: Option<&str>) -> Vec<String> {
    let target = sub
        .and_then(|name| command.find_subcommand(name))
        .unwrap_or(command);
    let mut names: Vec<String> = target
        .get_arguments()
        .flat_map(|arg| {
            arg.get_long()
                .map(|long| format!("--{long}"))
                .into_iter()
                .chain(arg.get_short().map(|short| format!("-{short}")))
        })
        .collect();
    names.extend(["--help", "-h"].map(str::to_owned));
    if sub.is_none() {
        names.extend(["--version", "-V"].map(str::to_owned));
    }
    names
}

/// The words an argument accepts beside its parsed form: `latest` for the version of `use` and
/// `install`.
fn named_values(sub: Option<&str>, arg: &str) -> Vec<&'static str> {
    match sub {
        Some("use" | "install") if arg.contains("VERSION") => vec!["latest"],
        _ => Vec::new(),
    }
}

fn context_text(err: &clap::Error, kind: ContextKind) -> Option<String> {
    match err.get(kind)? {
        ContextValue::String(text) => Some(text.clone()),
        ContextValue::Strings(texts) => Some(texts.join("', '")),
        _ => None,
    }
}

fn context_list(err: &clap::Error, kind: ContextKind) -> Vec<String> {
    match err.get(kind) {
        Some(ContextValue::Strings(texts)) => texts.clone(),
        Some(ContextValue::String(text)) => vec![text.clone()],
        _ => Vec::new(),
    }
}

/// Renders a clap parse failure of the root, or of its subcommand `sub`, in the shared form.
pub(super) fn clap_failure(
    command: &mut Command,
    sub: Option<&str>,
    err: &clap::Error,
) -> UsageError {
    // clap marks a counted flag `--verbose...`; the input had no dots.
    let arg = context_text(err, ContextKind::InvalidArg)
        .unwrap_or_default()
        .trim_end_matches("...")
        .to_owned();
    let (message, tips) = match err.kind() {
        ErrorKind::UnknownArgument if arg.starts_with('-') => {
            let candidates = options(command, sub);
            let tips = close(&arg, candidates.iter().map(String::as_str));
            (format!("unknown option '{arg}'"), tips)
        }
        ErrorKind::UnknownArgument => (format!("unexpected argument '{arg}'"), Vec::new()),
        ErrorKind::InvalidSubcommand => {
            let name = context_text(err, ContextKind::InvalidSubcommand).unwrap_or_default();
            let names = super::command_names(command);
            let tips = close(&name, names.iter().map(String::as_str));
            (format!("unknown command '{name}'"), tips)
        }
        ErrorKind::InvalidValue => {
            let value = context_text(err, ContextKind::InvalidValue).unwrap_or_default();
            let valid = context_list(err, ContextKind::ValidValue);
            let message = if value.is_empty() {
                format!("'{arg}' needs a value")
            } else {
                format!("invalid value '{value}' for '{arg}'")
            };
            (message, close(&value, valid.iter().map(String::as_str)))
        }
        ErrorKind::ValueValidation => {
            let value = context_text(err, ContextKind::InvalidValue).unwrap_or_default();
            let cause = err
                .source()
                .map(|cause| format!(": {cause}"))
                .unwrap_or_default();
            let tips = close(&value, named_values(sub, &arg));
            (format!("invalid value '{value}' for '{arg}'{cause}"), tips)
        }
        ErrorKind::TooManyValues => {
            let value = context_text(err, ContextKind::InvalidValue).unwrap_or_default();
            (
                format!("'{arg}' takes no value, but was given '{value}'"),
                Vec::new(),
            )
        }
        ErrorKind::InvalidUtf8 => ("an argument is not valid UTF-8".to_owned(), Vec::new()),
        ErrorKind::MissingRequiredArgument => (format!("missing '{arg}'"), Vec::new()),
        ErrorKind::ArgumentConflict => {
            let prior = context_text(err, ContextKind::PriorArg).unwrap_or_default();
            let message = if prior == arg || prior.is_empty() {
                format!("'{arg}' is given more than once")
            } else {
                format!("'{arg}' cannot be used with '{prior}'")
            };
            (message, Vec::new())
        }
        _ => {
            let rendered = err.render().to_string();
            let first = rendered.lines().next().unwrap_or_default();
            (first.trim_start_matches("error: ").to_owned(), Vec::new())
        }
    };
    usage_error(command, sub, &message, &tips)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_names_are_nearest_first_and_at_most_three() {
        let names = ["workspace", "hub", "runner", "install"];
        assert_eq!(close("wrkspace", names), ["workspace"]);
        assert_eq!(close("isntall", names), ["install"]);
        assert_eq!(close("hbu", names), ["hub"]);
        assert!(close("zzzzzz", names).is_empty());
        assert_eq!(close("--hlep", ["--verbose", "--help", "-h"]), ["--help"]);
        assert_eq!(
            close("abcd", ["abce", "abcf", "abcg", "abch", "zz"]).len(),
            MAX_TIPS
        );
        assert!(close("-x", ["-v", "-h", "-V", "--verbose"]).is_empty());
        assert!(close("--x", ["--offline"]).is_empty());
    }

    #[test]
    fn alternatives_read_as_a_list() {
        let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(alternatives(&names(&["a"])), "'a'");
        assert_eq!(alternatives(&names(&["a", "b"])), "'a' or 'b'");
        assert_eq!(alternatives(&names(&["a", "b", "c"])), "'a', 'b' or 'c'");
    }
}
