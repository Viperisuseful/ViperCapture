use vipercapture::contract::RenderRequest;
use vipercapture::server::{ServerConfig, create_state};
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let state = create_state(ServerConfig::from_env("127.0.0.1".into(), 0)).await?;
    eprintln!("startup {:?}", state.startup_error.read().await);
    let b = state
        .browser_for(vipercapture::contract::BrowserEngine::Chromium)
        .await?;
    eprintln!("browser connected {}", b.is_connected());
    let req = RenderRequest::parse_json(
        br#"{"html":"<h1>hello</h1>","output":"png","viewport":{"width":320,"height":240}}"#,
    )?;
    let artifact = state.engine.render(&b, &req, &state.config.limits).await?;
    println!(
        "{} bytes connected {}",
        artifact.body.len(),
        b.is_connected()
    );
    Ok(())
}
