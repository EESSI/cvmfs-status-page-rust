use anyhow::Result;
use clap::Parser;
use cvmfs_status_page_rust::updater::{Binary, MaintenanceCommand};
use status_application::{Generator, OutputPaths};
use status_presentation::Presentation;
use status_sources::NetworkSource;
use std::{path::PathBuf, sync::Arc, time::Duration};
#[derive(Parser, Debug)]
#[command(
    name = env!("CARGO_PKG_NAME"),
    about = "An EESSI status page generator.",
    author = env!("CARGO_PKG_AUTHORS"),
    version = env!("CARGO_PKG_VERSION"),
    args_conflicts_with_subcommands = true,
    after_help = "Set the RUST_LOG environment variable to your desired log level for logging."
)]
struct Opt {
    #[command(subcommand)]
    command: Option<MaintenanceCommand>,

    #[arg(
        short,
        long,
        default_value = ".",
        help = "Destination directory for the generated status page."
    )]
    destination: PathBuf,

    /// Store templates, history and generation state separately from public files.
    #[arg(long)]
    state_directory: Option<PathBuf>,

    /// Validate configuration, rules and output paths without writing files or scraping.
    #[arg(long, conflicts_with = "show_config")]
    check_config: bool,

    /// Omit Grafana settings, history paths and server contacts from status output.
    #[arg(long)]
    redact_metadata: bool,

    #[arg(
        short,
        long,
        default_value = "config.json",
        help = "Configuration file."
    )]
    configuration: PathBuf,

    #[arg(short, long, help = "Show the configuration and exit.")]
    show_config: bool,

    #[arg(short, long, help = "Force overwrite of existing files.")]
    force_resource_creation: bool,

    #[arg(
        short,
        long,
        default_value = "index.html",
        help = "Filename for the generated status page, will be placed in the destination directory."
    )]
    output_file: String,

    #[arg(
        short,
        long,
        default_value = "status.json",
        help = "Filename for the generated JSON status, will be placed in the destination directory."
    )]
    json_output_file: String,

    #[arg(
        long,
        default_value = "trends.html",
        help = "Filename for the generated trends page, will be placed in the destination directory."
    )]
    trends_output_file: String,

    #[arg(
        long,
        default_value = "trends.json",
        help = "Filename for the generated trends JSON, will be placed in the destination directory."
    )]
    trends_json_output_file: String,

    #[arg(
        short,
        long,
        help = "Generate Prometheus metrics in the destination directory."
    )]
    prometheus_metrics: bool,
}

fn main() -> Result<()> {
    env_logger::init();
    let mut args = Opt::parse();
    if let Some(command) = args.command.take() {
        return command.run(Binary::Generator);
    }
    tokio::runtime::Runtime::new()?.block_on(generate(args))
}

async fn generate(args: Opt) -> Result<()> {
    let config = cvmfs_status_page_rust::load_config(&args.configuration)?;
    if args.show_config {
        println!("{}", config.as_json());
        return Ok(());
    }
    let source = NetworkSource::new(&config, args.redact_metadata)?;
    let paths = OutputPaths::new(
        args.output_file,
        args.json_output_file,
        args.trends_output_file,
        args.trends_json_output_file,
        args.prometheus_metrics,
    )?;
    let state_root = args.state_directory.as_deref().unwrap_or(&args.destination);
    let separate = status_presentation::dependencies::validate_export(
        &paths,
        &args.destination,
        state_root,
        &args.configuration,
        &config.config().history,
    )?;
    if args.check_config {
        let http = config
            .config()
            .servers
            .iter()
            .filter(|s| s.uses_http())
            .count();
        if http > 0 {
            eprintln!("CVMFS uses HTTP for {http} configured server(s). Status observations are unauthenticated. The monitor does not verify manifest signatures.");
        }
        return Ok(());
    }
    let _output_lock = separate
        .then(|| status_storage_fs::lock_directory(&args.destination))
        .transpose()?;
    let storage = cvmfs_status_page_rust::storage(state_root, &config)?;
    let presentation = Arc::new(
        Presentation::destination_with_state(
            paths,
            &args.destination,
            state_root,
            args.force_resource_creation,
        )?
        .with_redacted_metadata(args.redact_metadata),
    );
    let compatibility = presentation.compatibility(&config);
    let history_enabled = config.config().history.enabled;
    let generator = Generator::new(
        config,
        storage,
        Arc::new(source),
        presentation,
        compatibility,
    );
    let (bundle, warnings) = generator
        .generate(Duration::from_secs(120))
        .await?
        .into_parts();
    let missing_history = history_enabled && bundle.get("history.json").is_none();
    tokio::task::spawn_blocking(move || status_presentation::export(&bundle, &args.destination))
        .await??;
    anyhow::ensure!(
        !missing_history,
        "published current status without history: {}",
        warnings.join(", ")
    );
    Ok(())
}
