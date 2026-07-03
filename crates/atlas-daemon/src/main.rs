use anyhow::Result;

use atlas_core::AtlasPaths;

#[tokio::main]
async fn main() -> Result<()> {
    let paths = AtlasPaths::resolve()?;
    atlas_daemon::run(paths).await
}
