use getopts::{Matches, Options};
use std::collections::BTreeMap;
use std::env;
use std::fs::read_to_string;
use std::io::{self, ErrorKind, Write};
use std::thread;
use std::time::Duration;
mod todotree;
use inotify::{Inotify, WatchMask};
use todotree::{TodoError, annotate, annotate::Annotator, tree::Tree};

fn main() -> Result<(), TodoError> {
    let args: Vec<String> = env::args().collect();
    let mut opts = Options::new();
    opts.optflag(
        "A",
        "auto-add",
        "Auto-add missing TODO definitions from dependencies.",
    );
    opts.optflag("C", "no-color", "Disable color output.");
    opts.optflag(
        "E",
        "example",
        "Print a sample input file to stdout, then exit.",
    );
    opts.optflag("M", "hide-comment", "Hide comment column.");
    opts.optflag("O", "hide-owner", "Hide owner column.");
    opts.optflag("R", "reverse", "Reverse tree order (root at bottom).");
    opts.optflag(
        "S",
        "sort",
        "Sort tasks that are dependencies of the same task.",
    );
    opts.optopt(
        "d",
        "depth",
        "Limit tree depth. A negative value hides leaf nodes.",
        "N",
    );
    opts.optmulti(
        "i",
        "input",
        "Read TODOs from FILE (default:  'todotree.md'). \
                        May be specified multiple times.",
        "FILE",
    );
    opts.optopt(
        "f",
        "format",
        "Output format: term | md | html | json (default: term).",
        "FORMAT",
    );
    opts.optopt(
        "w",
        "max-width",
        "Set maximum table width (default: 0, terminal width).",
        "N",
    );
    opts.optmulti(
        "o",
        "owner",
        "Show only TODOs owned by OWNER. May be specified multiple times.",
        "OWNER",
    );
    opts.optflag("q", "hide-done", "Hide completed TODOs.");
    opts.optflag("r", "refresh", "Auto-refresh when input file changes.");
    opts.optopt(
        "s",
        "separator",
        "Join multi-line comments with STRING (default: \"\\n\").",
        "STR",
    );
    opts.optopt(
        "",
        "annotate",
        "Print the input with each '# KEY-123' (Jira) and '# owner/repo#123' \
                        (GitHub) heading annotated with its link and title, \
                        using the instances in the JSON config FILE, then \
                        exit.",
        "FILE",
    );
    opts.optflag(
        "",
        "annotate-example",
        "Print a sample config for --annotate and exit.",
    );
    opts.optopt(
        "",
        "annotate-skiptls",
        "Same as --annotate, but skip TLS certificate verification, e.g. for \
                        an internal CA.",
        "FILE",
    );
    opts.optflag("h", "help", "Show this help and exit.");
    opts.optflag("", "version", "Show version information and exit.");
    let mut matches = opts.parse(&args[1..])?;
    if matches.opt_present("version") {
        return print_version();
    }
    if matches.opt_present("help") {
        return print_usage(&opts);
    }
    if matches.opt_present("annotate-example") {
        print!("{}", annotate::EXAMPLE);
        return Ok(());
    }
    if matches.opt_present("example") {
        let content = "\
# lawn
- @ Avery
- : mower
- % at noon
- % mow the lawn

# ~mower
- @ Brody
- % test the mower

# unicode
- : table arrow

# table
- % ╭─┬─╮
- % │ │ │
- % ├─┼─┤
- % │ │ │
- % ╰─┴─╯

# arrow
- % ▲ ▼ ◄ ►
";
        print!("{content}");
        return Ok(());
    }
    let mut inputs = matches.opt_strs("input");
    if inputs.is_empty() {
        inputs = vec!["todotree.md".to_string()];
    }
    let mut owners: BTreeMap<String, bool> = matches
        .opt_strs("owner")
        .into_iter()
        .map(|s| (s.to_string(), false))
        .collect::<BTreeMap<String, bool>>();
    if matches.opt_present("sort") {
        matches.free.sort();
    }
    let targets = if matches.free.is_empty() {
        &vec![]
    } else {
        &matches.free
    };
    let annotate_path = match (
        matches.opt_str("annotate"),
        matches.opt_str("annotate-skiptls"),
    ) {
        (Some(_), Some(_)) => {
            return Err(TodoError::Input(
                "--annotate and --annotate-skiptls are mutually exclusive"
                    .to_string(),
            ));
        }
        (Some(path), None) => Some((path, false)),
        (None, Some(path)) => Some((path, true)),
        (None, None) => None,
    };
    if let Some((path, skiptls)) = annotate_path {
        let annotator = Annotator::new(&path, skiptls)?;
        let mut out = io::stdout().lock();
        for mdfile in &inputs {
            out.write_all(
                annotator.annotate(&read_to_string(mdfile)?)?.as_bytes(),
            )?;
        }
        return Ok(());
    }
    loop {
        let rtn = print_tree(&matches, &inputs, &mut owners, targets);
        if !matches.opt_present("refresh") {
            return rtn;
        }
        if matches.opt_str("format").is_some_and(|s| s != "term") {
            return rtn;
        }
        if rtn.is_err() {
            if let Err(TodoError::Io(ref err)) = rtn {
                if err.kind() == io::ErrorKind::NotFound {
                    return rtn;
                }
            }
            println!("{:?}", rtn);
        }
        let mut inotify = Inotify::init()?;
        for mdfile in &inputs {
            if let Err(e) = inotify
                .watches()
                .add(mdfile, WatchMask::CLOSE | WatchMask::MODIFY)
            {
                if e.kind() == ErrorKind::NotFound {
                    thread::sleep(Duration::from_secs(1));
                } else {
                    return Err(TodoError::Input(format!(
                        "ERR-019: Inotify, {}",
                        e
                    )));
                }
            }
        }
        let mut buffer = [0u8; 4096];
        inotify.read_events_blocking(&mut buffer)?;
    }
}

fn print_tree(
    matches: &Matches,
    inputs: &Vec<String>,
    owners: &mut BTreeMap<String, bool>,
    targets: &[String],
) -> Result<(), TodoError> {
    if matches.opt_present("refresh") {
        print!("\x1B[2J\x1B[1;1H");
        io::stdout().flush()?;
    }
    let format = matches.opt_str("format").unwrap_or_default();
    let max_width: usize = match matches.opt_str("max-width") {
        Some(x) => x.parse()?,
        None => 0,
    };
    let depth: i32 = match matches.opt_str("depth") {
        Some(x) => x.parse()?,
        None => 0,
    };
    let separator = match matches.opt_str("separator") {
        Some(x) => x,
        None => "\n".to_string(),
    };
    let tree = Tree::new(
        inputs,
        owners,
        targets,
        max_width,
        &format,
        matches.opt_present("hide-done"),
        depth,
        &separator,
        matches.opt_present("no-color"),
        matches.opt_present("auto-add"),
        matches.opt_present("hide-comment"),
        matches.opt_present("hide-owner"),
        matches.opt_present("reverse"),
        matches.opt_present("sort"),
    )?;
    print!("{}", tree);
    Ok(())
}

fn print_version() -> Result<(), TodoError> {
    const VERSION: &str = env!("GIT_DESCRIBE");
    const LICENSE: &str = env!("CARGO_PKG_LICENSE");
    const AUTHOR: &str = env!("CARGO_PKG_AUTHORS");
    println!(
        "todotree {}, {} License, Copyright (c) {}",
        VERSION, LICENSE, AUTHOR
    );
    Ok(())
}

fn print_usage(opts: &Options) -> Result<(), TodoError> {
    print!(
        "{}",
        opts.usage(
            "\
Usage: todotree [options] [TODO]...

Description:
Visualizes tasks as a dependency tree instead of a flat list.
Highlights dependencies, color-codes task status, and uses a Markdown
format as input.

Repository: https://github.com/daimh/todotree

Examples:
    todotree -E; ls -l todotree.md
    cd examples
    todotree
    todotree -R
    todotree -o Avery -o Dad
    todotree -i todotree.md
    todotree -i todotree.md lawn
    todotree -A -i minimalist.md
    todotree --annotate-example > annotate.json
    todotree --annotate annotate.json

Annotate config (--annotate):
A JSON object mapping a Jira project key, GitHub \"owner/repo\", or \"owner\"
to an instance object with \"type\" (\"jira\" or \"github\") and \"url\"
(e.g. https://jira.a.example.com, https://api.github.com, or
https://github.example.com/api/v3). \"token\" is the token itself or the name
of an environment variable holding it; without one no credentials are sent.
For Jira with \"email\" (Atlassian Cloud) basic auth is used, else a bearer
token. GitHub always uses a bearer token. See --annotate-example.
"
        )
    );
    Ok(())
}

#[cfg(test)]
mod tests;
