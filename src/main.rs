#[tokio::main]
async fn main() {
    if let Err(err) = claude_guard::run().await {
        eprintln!("claude-guard: {err}");
        std::process::exit(1);
    }
}
