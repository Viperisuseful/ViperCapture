use playwright_rs::protocol::Playwright;
use vipercapture::contract::RenderRequest;
use vipercapture::engine::{RenderEngine, RenderLimits};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pw = Playwright::launch().await?;
    let browser = pw.chromium().launch().await?;
    let request = RenderRequest::parse_json(br#"{"html":"<h1>hello</h1>","output":"png","full_page":false,"viewport":{"width":320,"height":240}}"#)?;
    let artifact = RenderEngine::default()
        .render(&browser, &request, &RenderLimits::default())
        .await?;
    println!(
        "{} {} {} bytes {:?}",
        artifact.media_type,
        artifact.filename,
        artifact.body.len(),
        artifact.metadata
    );
    browser.close().await?;
    Ok(())
}
