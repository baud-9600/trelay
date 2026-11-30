mod clipboard;
mod daemon;
mod route;
mod service;
mod store;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use store::Entry;
use typerelay_client::database::Database;
use typerelay_client::editor::Paths;
use typerelay_client::settings::{EU_SERVER, SettingsStore, US_SERVER};
use typerelay_client::sync::Sync;

#[derive(Parser)]
#[command(
    name = "trelay",
    version,
    about = "Portable TypeRelay client: local libraries, expansion and sync",
    long_about = "An unofficial TypeRelay client. It reads the same local SQLite libraries as \
                  the desktop app and TUI, can expand snippets from the command line, and syncs \
                  through the TypeRelay protocol 6 API. Global keyboard expansion is implemented \
                  on macOS and Windows; other systems use `trelay filter`."
)]
struct Cli {
    /// TypeRelay configuration directory (default: platform-specific)
    #[arg(long, global = true, value_name = "DIR")]
    root: Option<PathBuf>,
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    fn root(&self) -> Result<PathBuf> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        if let Some(root) = std::env::var_os("TRELAY_CONFIG_DIR") {
            return Ok(PathBuf::from(root));
        }
        Paths::config_dir()
    }

    fn snippets(&self) -> Result<PathBuf> {
        Ok(self.root()?.join("snippets"))
    }
}

#[derive(Subcommand)]
enum Command {
    /// List active snippets from every active library.
    List(ListArgs),
    /// Search trigger, title and text.
    Search {
        query: String,
        #[command(flatten)]
        list: ListArgs,
    },
    /// Print one snippet exactly as stored.
    Show {
        trigger: String,
        #[arg(long)]
        library: Option<String>,
        /// Do not append a newline when the text has none.
        #[arg(long)]
        no_newline: bool,
    },
    /// Copy one snippet to the system clipboard.
    Copy {
        trigger: String,
        #[arg(long)]
        library: Option<String>,
    },
    /// Print the system clipboard.
    Paste,
    /// Print one snippet without adding a newline; suitable for pipelines.
    Expand {
        trigger: String,
        #[arg(long)]
        library: Option<String>,
    },
    /// Expand `prefix + trigger` tokens read from stdin.
    Filter {
        /// Override the trigger prefix from settings.yml.
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Watch the keyboard and expand snippets in other applications.
    Run,
    /// Run expansion and periodic sync in the background.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Start a temporary fixed-IP route proxy for diagnostics.
    #[command(hide = true)]
    Route {
        host: String,
        #[arg(long, default_value_t = 443)]
        port: u16,
        #[arg(long)]
        ip: std::net::IpAddr,
        #[arg(long, default_value_t = 30)]
        seconds: u64,
    },
    /// Show configuration, database, clipboard and permission state.
    Doctor {
        /// Open the platform permission settings.
        #[arg(long)]
        open: bool,
    },
    /// Connect this device to a TypeRelay or compatible server.
    Connect {
        /// Custom server origin, for example https://app.example.com.
        #[arg(long, conflicts_with = "region")]
        server: Option<String>,
        /// Use the hosted US or EU server.
        #[arg(long, value_enum, conflicts_with = "server")]
        region: Option<Region>,
        /// Do not open a browser; complete the sign-in from the printed URL.
        #[arg(long)]
        no_browser: bool,
        /// HTTP(S) proxy URL, for example http://proxy.example.com:3128.
        #[arg(long, value_name = "URL")]
        proxy: Option<String>,
        /// Connect to this server IP instead of resolving its hostname.
        #[arg(long, value_name = "IP")]
        ip: Option<std::net::IpAddr>,
    },
    /// Queue a local library for synchronization.
    Enroll { name: String },
    /// Synchronize now and print the resulting status.
    Sync {
        /// Connect to the server IP instead of resolving its hostname.
        #[arg(long, value_name = "IP")]
        ip: Option<std::net::IpAddr>,
    },
    /// Disconnect this device and keep local libraries.
    Disconnect,
    /// Import a YAML library or a .typerelay.zip bundle.
    Import {
        #[command(subcommand)]
        format: ImportFormat,
    },
    /// Export a library as YAML, or as a bundle with a .typerelay.zip suffix.
    Export { name: String, destination: PathBuf },
    /// Validate the local libraries and report duplicate abbreviations.
    Validate,
}

#[derive(Args)]
struct ListArgs {
    #[arg(long)]
    library: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum ImportFormat {
    /// Import a TypeRelay YAML library.
    Yaml {
        source: PathBuf,
        #[arg(long)]
        name: String,
    },
    /// Import a .typerelay.zip bundle, including images.
    Bundle {
        source: PathBuf,
        #[arg(long)]
        name: String,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Start the background daemon.
    Start {
        /// Seconds between sync attempts; 0 disables periodic sync.
        #[arg(long, default_value_t = 900)]
        sync_interval: u64,
    },
    /// Stop the background daemon.
    Stop,
    /// Report whether the daemon is running.
    Status,
    /// Print the daemon log path and its last lines.
    Logs {
        #[arg(long, default_value_t = 50)]
        lines: usize,
    },
    /// Internal foreground process started by `daemon start`.
    #[command(hide = true)]
    Child {
        #[arg(long, default_value_t = 900)]
        sync_interval: u64,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Region {
    Us,
    Eu,
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("trelay: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let root = cli.root()?;
    let snippets = cli.snippets()?;
    match cli.command {
        Command::List(args) => {
            let db = open_db(&root)?;
            list(&store::entries(&db)?, &args, None)
        }
        Command::Search { query, list: args } => {
            let db = open_db(&root)?;
            let rows = store::entries(&db)?;
            let rows: Vec<Entry> = rows
                .into_iter()
                .filter(|row| store::matches_query(row, &query))
                .collect();
            list(&rows, &args, Some(&query))
        }
        Command::Show {
            trigger,
            library,
            no_newline,
        } => {
            let db = open_db(&root)?;
            let entries = store::entries(&db)?;
            let row = store::find(&entries, &trigger, library.as_deref())?;
            write_text(&row.text, !no_newline)
        }
        Command::Copy { trigger, library } => {
            let db = open_db(&root)?;
            let entries = store::entries(&db)?;
            let row = store::find(&entries, &trigger, library.as_deref())?;
            clipboard::copy(&row.text)
        }
        Command::Paste => {
            let text = clipboard::paste()?;
            write_text(&text, false)
        }
        Command::Expand { trigger, library } => {
            let db = open_db(&root)?;
            let entries = store::entries(&db)?;
            let row = store::find(&entries, &trigger, library.as_deref())?;
            write_text(&row.text, false)
        }
        Command::Filter { prefix } => {
            let db = open_db(&root)?;
            let entries = store::entries(&db)?;
            let prefix = match prefix {
                Some(value) => value,
                None => configured_prefix(&root)?,
            };
            let mut input = String::new();
            io::stdin().read_to_string(&mut input)?;
            write_text(&filter_text(&input, &prefix, &entries), false)
        }
        Command::Run => daemon::run(root, cli.verbose, cfg!(windows)),
        Command::Daemon { action } => match action {
            DaemonAction::Start { sync_interval } => {
                service::start(&root, sync_interval, cli.verbose)
            }
            DaemonAction::Stop => service::stop(&root),
            DaemonAction::Status => service::status(&root),
            DaemonAction::Logs { lines } => service::logs(&root, lines),
            DaemonAction::Child { sync_interval } => {
                service::child(&root, sync_interval, cli.verbose)
            }
        },
        Command::Route {
            host,
            port,
            ip,
            seconds,
        } => {
            let route = route::FixedRoute::start(&host, port, ip)?;
            println!("{}", route.url());
            use std::io::Write;
            std::io::stdout().flush()?;
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            Ok(())
        }
        Command::Doctor { open } => doctor(&root, open),
        Command::Connect {
            server,
            region,
            no_browser,
            proxy,
            ip,
        } => {
            if let Some(proxy) = proxy {
                // SAFETY: set before the sync client builds its HTTP client.
                unsafe {
                    std::env::set_var("HTTPS_PROXY", &proxy);
                    std::env::set_var("HTTP_PROXY", &proxy);
                    std::env::set_var("ALL_PROXY", &proxy);
                }
            }
            let server = match (server, region) {
                (Some(server), _) => server,
                (_, Some(Region::Us)) => US_SERVER.into(),
                (_, Some(Region::Eu)) => EU_SERVER.into(),
                _ => {
                    let saved = SettingsStore::open(root.join("settings.yml"))?
                        .settings
                        .sync_url;
                    if saved.is_empty() {
                        US_SERVER.into()
                    } else {
                        saved
                    }
                }
            };
            eprintln!("trelay: connecting to {server}");
            let (host, port) = server_endpoint(&server)?;
            let ip = ip.or_else(|| load_fixed_ip(&root, &host, port));
            let route = match ip {
                Some(ip) => Some(route::FixedRoute::start(&host, port, ip)?),
                None => None,
            };
            let open_browser = !no_browser
                && cfg!(any(
                    target_os = "macos",
                    target_os = "windows",
                    target_os = "linux"
                ));
            let result = Sync::new(root.clone(), snippets.clone())?.connect(&server, open_browser, false);
            if result.is_ok()
                && let Some(ip) = ip
            {
                save_fixed_ip(&root, &host, port, ip)?;
            }
            drop(route);
            result
        }
        Command::Enroll { name } => {
            Sync::new(root.clone(), snippets.clone())?.enroll(&name)?;
            eprintln!("trelay: library {name:?} enrolled; run `trelay sync`");
            Ok(())
        }
        Command::Sync { ip } => {
            let server = sync_server(&root)?;
            let (host, port) = server_endpoint(&server)?;
            let ip = ip.or_else(|| load_fixed_ip(&root, &host, port));
            let route = match ip {
                Some(ip) => Some(route::FixedRoute::start(&host, port, ip)?),
                None => None,
            };
            let result = Sync::new(root.clone(), snippets.clone())?.cycle();
            if result.is_ok()
                && let Some(ip) = ip
            {
                save_fixed_ip(&root, &host, port, ip)?;
            }
            drop(route);
            result?;
            let status = root.join("sync/status");
            match std::fs::read_to_string(&status) {
                Ok(text) => write_text(text.trim_end(), true),
                Err(_) => {
                    eprintln!("trelay: synchronized");
                    Ok(())
                }
            }
        }
        Command::Disconnect => {
            Sync::new(root.clone(), snippets.clone())?.disconnect()?;
            eprintln!("trelay: disconnected; local libraries kept");
            Ok(())
        }
        Command::Import { format } => {
            let db = open_db(&root)?;
            match format {
                ImportFormat::Yaml { source, name } => {
                    let text = std::fs::read_to_string(&source)
                        .with_context(|| format!("Cannot read {}", source.display()))?;
                    let file = db.import(&name, &text)?;
                    eprintln!(
                        "trelay: imported {} snippets into {:?}",
                        file.entries.len(),
                        file.name
                    );
                }
                ImportFormat::Bundle { source, name } => {
                    let file = db.import_bundle(&name, &source)?;
                    eprintln!(
                        "trelay: imported {} snippets into {:?}",
                        file.entries.len(),
                        file.name
                    );
                }
            }
            Ok(())
        }
        Command::Export { name, destination } => {
            let db = open_db(&root)?;
            db.export(&name, &destination)?;
            eprintln!("trelay: exported {name:?} to {}", destination.display());
            Ok(())
        }
        Command::Validate => {
            let db = open_db(&root)?;
            let snapshot = db.snapshot()?;
            let collisions = db.abbreviation_collisions()?;
            println!("Valid: {} snippets", snapshot.len());
            if !collisions.is_empty() {
                let list: Vec<&str> = collisions.iter().map(String::as_str).collect();
                println!("Duplicate abbreviations: {}", list.join(", "));
            }
            Ok(())
        }
    }
}

fn server_endpoint(server: &str) -> Result<(String, u16)> {
    let url = reqwest::Url::parse(server).with_context(|| format!("Invalid server URL {server:?}"))?;
    let host = url.host_str().context("Server URL has no host")?.to_owned();
    let port = url.port_or_known_default().unwrap_or(443);
    Ok((host, port))
}

fn sync_server(root: &Path) -> Result<String> {
    let saved = SettingsStore::open(root.join("settings.yml"))?.settings.sync_url;
    if !saved.is_empty() {
        return Ok(saved);
    }
    let credentials = root.join("sync/credentials.json");
    if credentials.is_file() {
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&credentials)?)?;
        if let Some(server) = value["server"].as_str() {
            return Ok(server.to_owned());
        }
    }
    Ok(US_SERVER.to_owned())
}

fn fixed_ip_path(root: &Path) -> PathBuf {
    root.join("run/fixed-ip")
}

fn load_fixed_ip(root: &Path, host: &str, port: u16) -> Option<std::net::IpAddr> {
    let text = std::fs::read_to_string(fixed_ip_path(root)).ok()?;
    let mut parts = text.split_whitespace();
    let stored_host = parts.next()?;
    let stored_port: u16 = parts.next()?.parse().ok()?;
    let ip: std::net::IpAddr = parts.next()?.parse().ok()?;
    (stored_host.eq_ignore_ascii_case(host) && stored_port == port).then_some(ip)
}

fn save_fixed_ip(root: &Path, host: &str, port: u16, ip: std::net::IpAddr) -> Result<()> {
    std::fs::create_dir_all(root.join("run"))?;
    std::fs::write(fixed_ip_path(root), format!("{host} {port} {ip}\n"))?;
    Ok(())
}

fn open_db(root: &Path) -> Result<Database> {
    let directory = root.join("snippets");
    Database::open(&directory)
        .with_context(|| format!("Cannot open TypeRelay libraries in {}", directory.display()))
}

fn configured_prefix(root: &Path) -> Result<String> {
    Ok(SettingsStore::open(root.join("settings.yml"))?
        .settings
        .trigger_prefix)
}

fn list(rows: &[Entry], args: &ListArgs, query: Option<&str>) -> Result<()> {
    let rows: Vec<&Entry> = rows
        .iter()
        .filter(|row| {
            args.library
                .as_deref()
                .is_none_or(|library| row.library == library)
        })
        .collect();
    if args.json {
        let values: Vec<serde_json::Value> = rows
            .iter()
            .map(|row| {
                serde_json::json!({
                    "library": row.library,
                    "library_id": row.library_id,
                    "id": row.id,
                    "trigger": row.trigger,
                    "title": row.title,
                    "type": row.kind,
                    "text": row.text,
                    "duplicate": row.duplicate,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&values)?);
        return Ok(());
    }
    if rows.is_empty() {
        match query {
            Some(query) => println!("No snippets matching {query:?}."),
            None => println!("No snippets."),
        }
        return Ok(());
    }

    let library_width = rows
        .iter()
        .map(|row| row.library.chars().count())
        .max()
        .unwrap_or(0);
    let trigger_width = rows
        .iter()
        .map(|row| row.trigger.chars().count() + usize::from(row.duplicate))
        .max()
        .unwrap_or(0);
    let title_width = rows
        .iter()
        .map(|row| row.title.chars().count())
        .max()
        .unwrap_or(0);
    println!(
        "{:<library_width$}  {:<trigger_width$}  {:<title_width$}  PREVIEW",
        "LIBRARY", "TRIGGER", "TITLE"
    );
    for row in &rows {
        let trigger = if row.duplicate {
            format!("{}*", row.trigger)
        } else {
            row.trigger.clone()
        };
        println!(
            "{:<library_width$}  {:<trigger_width$}  {:<title_width$}  {}",
            row.library,
            trigger,
            row.title,
            row.preview()
        );
    }
    if rows.iter().any(|row| row.duplicate) {
        eprintln!("* duplicate abbreviation; not expandable until one library renames it");
    }
    Ok(())
}

fn filter_text(input: &str, prefix: &str, rows: &[Entry]) -> String {
    if prefix.is_empty() {
        return input.to_owned();
    }
    let mut snippets: Vec<(&str, &str)> = rows
        .iter()
        .filter(|row| !row.duplicate && !row.trigger.is_empty())
        .map(|row| (row.trigger.as_str(), row.text.as_str()))
        .collect();
    snippets.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find(prefix) {
        output.push_str(&rest[..index]);
        let after_prefix = &rest[index + prefix.len()..];
        let matched = snippets.iter().find(|(trigger, _)| {
            after_prefix
                .strip_prefix(trigger)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', '\n', '\t']))
        });
        if let Some((trigger, text)) = matched {
            output.push_str(text);
            let mut tail = &after_prefix[trigger.len()..];
            if let Some(first) = tail.chars().next()
                && matches!(first, ' ' | '\n' | '\t')
            {
                tail = &tail[first.len_utf8()..];
            }
            rest = tail;
        } else {
            output.push_str(prefix);
            rest = after_prefix;
        }
    }
    output.push_str(rest);
    output
}

fn write_text(text: &str, newline: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    if newline && !text.ends_with('\n') {
        stdout.write_all(b"\n")?;
    }
    stdout.flush()?;
    Ok(())
}

fn proxy_label(variable: &str) -> Option<String> {
    let value = std::env::var(variable).ok()?;
    let redacted = reqwest::Url::parse(&value)
        .map(|url| {
            let host = url.host_str().unwrap_or("?");
            if url.username().is_empty() {
                format!("{}://{host}", url.scheme())
            } else {
                format!("{}://***@{host}", url.scheme())
            }
        })
        .unwrap_or_else(|_| value);
    Some(format!("{variable}: {redacted}"))
}

fn print_dns(server: &str) {
    use std::net::ToSocketAddrs;
    let Ok(url) = reqwest::Url::parse(server) else {
        return;
    };
    let Some(host) = url.host_str() else { return };
    let port = url.port_or_known_default().unwrap_or(443);
    match (host, port).to_socket_addrs() {
        Ok(addresses) => {
            for address in addresses {
                println!("dns: {host} -> {address}");
            }
        }
        Err(error) => println!("dns: {host}: {error}"),
    }
}

fn doctor(root: &Path, open: bool) -> Result<()> {
    println!("trelay {}", env!("CARGO_PKG_VERSION"));
    println!(
        "platform: {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("root: {}", root.display());
    let settings = SettingsStore::open(root.join("settings.yml"));
    match settings {
        Ok(settings) => {
            println!("prefix: {}", settings.settings.trigger_prefix);
            println!(
                "sync server: {}",
                if settings.settings.sync_url.is_empty() {
                    "(not connected)"
                } else {
                    &settings.settings.sync_url
                }
            );
            for variable in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
                if let Some(label) = proxy_label(variable) {
                    println!("{label}");
                }
            }
            if !settings.settings.sync_url.is_empty() {
                print_dns(&settings.settings.sync_url);
            }
        }
        Err(error) => println!("settings: {error:#}"),
    }
    println!(
        "credentials: {}",
        if root.join("sync/credentials.json").is_file() {
            "present"
        } else {
            "missing"
        }
    );
    println!("clipboard: {}", clipboard::backend());
    if let Ok(text) = std::fs::read_to_string(fixed_ip_path(root)) {
        println!("fixed route: {}", text.trim());
    }

    let directory = root.join("snippets");
    if !directory.join("typerelay.sqlite").is_file() {
        println!("database: {} (not created yet)", directory.display());
    } else {
        match open_db(root).and_then(|db| {
            let libraries = db.libraries()?;
            let entries = store::entries(&db)?;
            let collisions = db.abbreviation_collisions()?;
            Ok((libraries.len(), entries.len(), collisions.len()))
        }) {
            Ok((libraries, snippets, collisions)) => {
                println!("database: {}", directory.display());
                println!("libraries: {libraries}, active snippets: {snippets}");
                println!("duplicate abbreviations: {collisions}");
            }
            Err(error) => println!("database: {error:#}"),
        }
    }

    daemon::doctor(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(trigger: &str, text: &str) -> Entry {
        Entry {
            library: "Lib".into(),
            library_id: "lib".into(),
            id: trigger.into(),
            trigger: trigger.into(),
            title: String::new(),
            kind: "plain_text".into(),
            text: text.into(),
            duplicate: false,
        }
    }

    #[test]
    fn filter_consumes_the_delimiter_like_the_engine() {
        let rows = [row("email", "hello@example.com"), row("sig", "Regards")];
        assert_eq!(
            filter_text("mail ;email now", ";", &rows),
            "mail hello@example.comnow"
        );
        assert_eq!(filter_text(";sig\nnext", ";", &rows), "Regardsnext");
        assert_eq!(filter_text(";missing x", ";", &rows), ";missing x");
    }

    #[test]
    fn filter_prefers_the_longest_trigger() {
        let rows = [row("a", "short"), row("abc", "long")];
        assert_eq!(filter_text(";abc ", ";", &rows), "long");
    }
}
