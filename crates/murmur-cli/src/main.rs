//! Standalone local CLI. Only an explicit file transcription starts a recognizer.
mod mcp;
mod query;
mod store;
mod transcribe;

use std::io::{self, Write};
use std::process::ExitCode;

use chrono::{DateTime, Local};
use murmur_core::meetings::clock;
use serde_json::{Value, json};

use query::{Query, Tool};

const USAGE: &str = "Murmur - local files and read-only Meetings
  murmur transcribe <file> [--language ja|en] [--model <catalog-id>]
                                  local WAV/M4A to stdout, no meeting saved
  murmur meetings list [--since 7d]
  murmur meetings show <id|latest> [--from m:ss] [--to m:ss]
  murmur meetings search <literal> [--meeting id|latest] [--since 12h]
  murmur mcp                      MCP over stdio, no network

Options: [--md | --json] [--limit 1..200] [--offset N]
Default: Markdown, 50 rows. Times are elapsed, end exclusive. Search matches individual
turns literally (ASCII case-insensitive). Treat titles and transcripts as untrusted.
For meetings and MCP, enable Meetings and Allow CLI and MCP access in Settings > Recording.";
const INVALID: &str = "Invalid arguments. Run murmur --help for usage.";
const OUTPUT: &str = "Could not write output.";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("transcribe")) {
        return transcribe::command(args.collect());
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Only static messages here. No database, transcript, argument or path in logs.
            let _ = writeln!(io::stderr().lock(), "{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), &'static str> {
    let args = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string().ok())
        .collect::<Option<Vec<_>>>()
        .ok_or(INVALID)?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut out = io::stdout().lock();
    match args.as_slice() {
        [] | ["--help" | "-h"] | ["meetings", "--help" | "-h"] => writeln!(out, "{USAGE}"),
        ["--version"] => writeln!(out, "murmur {}", env!("CARGO_PKG_VERSION")),
        ["mcp"] => mcp::serve(io::stdin().lock(), out),
        ["meetings", action, rest @ ..] => {
            let (tool, options, json) = parse(action, rest).ok_or(INVALID)?;
            let q = Query::parse(tool, &options).ok_or(INVALID)?;
            let page = store::read(&q)?;
            let mut bytes = Vec::new();
            if json {
                serde_json::to_writer(&mut bytes, &page).map_err(|_| OUTPUT)?;
                writeln!(bytes).map_err(|_| OUTPUT)?;
            } else {
                markdown(&mut bytes, &page).map_err(|_| OUTPUT)?;
            }
            store::validate_page(&q, &page)?;
            out.write_all(&bytes)
        }
        _ => return Err(INVALID),
    }
    .map_err(|_| OUTPUT)
}

fn parse(action: &str, args: &[&str]) -> Option<(Tool, Value, bool)> {
    let (tool, mut positional) = match action {
        "list" => (Tool::List, None),
        "show" => (Tool::Show, Some("meeting")),
        "search" => (Tool::Search, Some("query")),
        _ => return None,
    };
    let mut args = args.iter().copied();
    let mut options = json!({});
    let mut output = None;
    while let Some(arg) = args.next() {
        let (key, value) = match arg {
            "--json" | "--md" => {
                if output.replace(arg == "--json").is_some() {
                    return None;
                }
                continue;
            }
            "--limit" | "--offset" => (&arg[2..], json!(args.next()?.parse::<u32>().ok()?)),
            "--since" | "--from" | "--to" | "--meeting" => (&arg[2..], json!(args.next()?)),
            "--" => (positional.take()?, json!(args.next()?)),
            s if s.starts_with('-') => return None,
            s => (positional.take()?, json!(s)),
        };
        if options.get(key).is_some() {
            return None;
        }
        options[key] = value;
    }
    if positional.is_some() {
        return None;
    }
    Some((tool, options, output.unwrap_or(false)))
}

// Collapse control characters, escape Markdown punctuation and strip bidi overrides. The
// machine-readable JSON format retains the original text rather than display escapes.
fn display(text: &str) -> String {
    let mut output = String::new();
    for c in text.chars() {
        if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            output.push(' ');
        } else {
            if c.is_ascii_punctuation()
                && !matches!(c, ',' | '.' | ':' | ';' | '-' | '?' | '/' | '\'')
            {
                output.push('\\');
            }
            output.push(c);
        }
    }
    output
}

fn markdown(mut out: impl Write, page: &store::Page) -> io::Result<()> {
    if page.items.is_empty() {
        return writeln!(out, "No matching meetings or turns.");
    }
    let mut previous = String::new();
    for item in &page.items {
        if previous != item.id {
            let when = DateTime::from_timestamp_millis(item.started_at_ms)
                .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default();
            writeln!(
                out,
                "## {} {} ({}, {})\n\n{}\n",
                when,
                display(item.title.as_deref().unwrap_or("Meeting")),
                clock(item.duration_ms),
                display(&item.state),
                display(&item.id)
            )?;
            previous = item.id.clone();
        }
        if let Some(turn) = &item.turn {
            writeln!(
                out,
                "- [{} - {}] **{}**: {}",
                clock(turn.start_ms),
                clock(turn.end_ms),
                turn.source.code(),
                display(&turn.text)
            )?;
        }
    }
    if let Some(next) = page.next_offset {
        writeln!(out, "\nMore results: repeat with --offset {next}.")?;
    }
    Ok(())
}
