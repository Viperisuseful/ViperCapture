use playwright_rs::protocol::Playwright;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pw = Playwright::launch().await?;
    let b = pw.chromium().launch().await?;
    println!("pid {} browser {}", std::process::id(), b.is_connected());
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    Ok(())
}
