use clap::{Parser, Subcommand};
use vipercapture::cli::{self, CaptureArgs};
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
    /// Stop a running local API server gracefully.
    Kill,
    /// Open the desktop capture studio (requires the vipercapture-gui binary).
    Gui,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let cli = Cli::parse();
    let result = run(cli).await;
    if let Err(error) = result {
        std::process::exit(cli::emit_error(&error));
    }
}

async fn run(cli: Cli) -> cli::CliResult<()> {
    let server = cli.server.clone();
    let api_key = cli::api_key(cli.api_key.as_deref());
    let key = api_key.as_deref();
    match cli.command.unwrap_or(Command::Serve {
        host: "127.0.0.1".into(),
        port: 8787,
    }) {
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
        Command::InstallBrowsers => playwright_rs::install_browsers(None)
            .await
            .map_err(|e| cli::CliError::new(e.to_string())),
        Command::Kill => cli::cmd_kill(&server).await,
        Command::Gui => cli::cmd_gui(),
    }
}
