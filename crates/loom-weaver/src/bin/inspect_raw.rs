use futures_util::StreamExt;
use tokio_tungstenite::{connect_async, tungstenite::protocol::Message};
use url::Url;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = Url::parse("wss://jetstream2.us-east.bsky.network/subscribe")?;

    println!("Connecting to {}", url);
    let (ws_stream, _) = connect_async(url).await?;
    println!("Connected");

    let (_, mut read) = ws_stream.split();

    let mut count = 0;
    while let Some(message) = read.next().await {
        let message = message?;
        if let Message::Text(text) = message {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) {
                println!("--- Event {} ---", count + 1);
                println!("{}", serde_json::to_string_pretty(&json)?);
                count += 1;
            }
        }

        if count >= 2 {
            break;
        }
    }

    Ok(())
}
