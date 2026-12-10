use clap::{Parser, Subcommand};
use vipercapture::server::{serve, ServerConfig};

#[derive(Parser)]
#[command(name = "vipercapture", version, about = "Self-hosted browser rendering API")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Start the HTTP rendering service.
    Serve {
        #[arg(long, default_value = "127.0.0.1")] host: String,
        #[arg(long, default_value_t = 8787)] port: u16,
    },
    /// Install Playwright browser binaries used by the service.
    InstallBrowsers,
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Serve { host: "127.0.0.1".into(), port: 8787 }) {
        Command::Serve { host, port } => serve(ServerConfig::from_env(host, port)).await,
        Command::InstallBrowsers => { playwright_rs::install_browsers(None).await?; Ok(()) }
    }
}
