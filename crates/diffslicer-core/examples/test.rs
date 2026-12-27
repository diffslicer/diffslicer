use std::path::Path;

use diffslicer_core::{Splitter, config::DiffslicerConfig};
use tokio::{fs::File, io::AsyncReadExt};

#[tokio::main]
pub async fn main() {
    let path = Path::new("/home/s3rius/.config/diffslicer/config.toml");
    let mut a = File::open(&path).await.unwrap();
    let mut contents = String::new();
    a.read_to_string(&mut contents).await.unwrap();
    let conf = toml::de::from_str::<DiffslicerConfig>(&contents).unwrap();
    let mut splitter = Splitter::new(Path::new("/tmp/shit-tmp1/"), conf);
    splitter
        .split(Some("209cb675"), "caf05209", 3, None, None, None)
        .await
        .unwrap();
}
