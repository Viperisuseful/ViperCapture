use clap::{Parser, Subcommand};
use vipercapture::cli::{self, CaptureArgs};
use vipercapture::launcher;
use vipercapture::server::{ServerConfig, serve};

#[derive(Parser)]
#[command(
    name = "vipercapture",
    version,
    about = "Self-hosted browser rendering API"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// API base URL.
    #[arg(long, default_value = cli::DEFAULT_SERVER, global = true)]
    server: String,
    /// Bearer token. Otherwise VIPERCAPTURE_API_KEY or VIPERCAPTURE_ADMIN_TOKEN.
    #[arg(long, global = true)]
    api_key: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Start the HTTP rendering service.
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
    /// Capture a URL, HTML document, or Markdown input to an image or document.
    Capture {
        #[command(flatten)]
        args: Box<CaptureArgs>,
    },
    /// Manage async render jobs.
    Jobs {
        #[command(subcommand)]
        command: cli::JobsCommand,
    },
    /// Manage cron render schedules.
    Schedules {
        #[command(subcommand)]
        command: cli::SchedulesCommand,
    },
    /// Manage persistent browser profiles.
    Profiles {
        #[command(subcommand)]
        command: cli::ProfilesCommand,
    },
    /// Manage visual regression baselines.
    Baselines {
        #[command(subcommand)]
        command: cli::BaselinesCommand,
    },
    /// Manage local capture presets.
    Preset {
        #[command(subcommand)]
        command: cli::PresetCommand,
    },
    /// Control-plane administration.
    Admin {
        #[command(subcommand)]
        command: cli::AdminCommand,
    },
    /// Install Playwright browser binaries used by the service.
    InstallBrowsers,
    /// Stop every running local ViperCapture server.
    Kill,
    /// Open the desktop capture studio (built on first use if missing).
    Gui,
    /// Rebuild ViperCapture from the latest release source.
    Update {
        /// Only report the installed version.
        #[arg(long)]
        check: bool,
    },
}

fn main() {
    // Before the runtime starts: environment writes are only sound while
    // this is the only thread.
    vipercapture::launcher::prepare_process_env();
    let cli = Cli::parse();
    let serving = matches!(cli.command, None | Some(Command::Serve { .. }));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(if serving {
            "warn,vipercapture=info"
        } else {
            "warn"
        })
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
    if !matches!(cli.command, Some(Command::Update { .. })) {
        launcher::migrate_legacy_shim();
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let result = runtime.block_on(run(cli));
    // Do not wait on blocking tasks (stdin readers, browser drivers) at exit.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    if let Err(error) = result {
        std::process::exit(cli::emit_error(&error));
    }
}

async fn run(cli: Cli) -> cli::CliResult<()> {
    let server = cli.server.clone();
    let api_key = cli::api_key(cli.api_key.as_deref());
    let key = api_key.as_deref();
    let Some(command) = cli.command else {
        return launcher::cmd_launch("127.0.0.1".into(), 8787).await;
    };
    match command {
        Command::Serve { host, port } => serve(ServerConfig::from_env(host, port))
            .await
            .map_err(|e| cli::CliError::new(e.to_string())),
        Command::Capture { args } => {
            let mut args = *args;
            args.server = server.clone();
            args.api_key = key.map(str::to_string);
            let path = cli::cmd_capture(args).await?;
            println!("{}", path.display());
            Ok(())
        }
        Command::Jobs { command } => cli::cmd_jobs(&server, key, &command).await,
        Command::Schedules { command } => cli::cmd_schedules(&server, key, &command).await,
        Command::Profiles { command } => cli::cmd_profiles(&server, key, &command).await,
        Command::Baselines { command } => cli::cmd_baselines(&server, key, &command).await,
        Command::Preset { command } => cli::cmd_preset(&command).await,
        Command::Admin { command } => cli::cmd_admin(&server, key, &command).await,
        Command::InstallBrowsers => launcher::install_browsers().await,
        Command::Kill => launcher::cmd_kill(&server).await,
        Command::Gui => launcher::cmd_gui(&server).await,
        Command::Update { check } => launcher::cmd_update(check).await,
    }
}
