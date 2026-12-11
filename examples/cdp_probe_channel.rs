use playwright_rs::protocol::Playwright;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pw = Playwright::launch().await?;
    let browser = pw
        .chromium()
        .launch_with_options(
            playwright_rs::api::LaunchOptions::new()
                .headless(true)
                .channel("chromium".into()),
        )
        .await?;
    let context = browser.new_context().await?;
    let page = context.new_page().await?;
    page.set_content(
        "<h1>hello</h1>",
        playwright_rs::protocol::GotoOptions::new(),
    )
    .await?;
    println!(
        "url {} content len {}",
        page.url(),
        page.content().await?.len()
    );
    let normal = page.screenshot(None).await?;
    println!("normal bytes {}", normal.len());
    let session = context.new_cdp_session(&page).await?;
    let result=session.send("Page.captureScreenshot",Some(serde_json::json!({"format":"png","fromSurface":true,"captureBeyondViewport":false}))).await?;
    println!(
        "cdp result {} keys {:?}",
        result.to_string().chars().take(200).collect::<String>(),
        result.as_object().map(|o| o.keys().collect::<Vec<_>>())
    );
    println!(
        "data len {:?}",
        result.get("data").and_then(|v| v.as_str()).map(|s| s.len())
    );
    session.detach().await.ok();
    context.close().await.ok();
    browser.close().await.ok();
    Ok(())
}
