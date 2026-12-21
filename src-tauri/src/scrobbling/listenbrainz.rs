use super::Listen;
use reqwest::{header::HeaderValue, Client, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

const ROOT: &str = "https://api.listenbrainz.org/1";

pub(super) fn minimum_ms(duration: u64) -> u64 {
    duration.div_ceil(2).min(240_000)
}

pub(super) struct Worker {
    pub(super) sender: mpsc::Sender<Listen>,
    task: tauri::async_runtime::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing the sender alone lets recv drain the queue, even after backoff.
        self.task.abort();
    }
}

pub(super) fn start(token: &str) -> Option<Worker> {
    let mut auth = authorization(token)?;
    auth.set_sensitive(true);
    let (sender, mut receiver) = mpsc::channel::<Listen>(16);
    let task = tauri::async_runtime::spawn(async move {
        let Ok(client) = Client::builder()
            .user_agent(concat!(
                "Sunder/",
                env!("CARGO_PKG_VERSION"),
                " (https://github.com/FrogSnot/Sunder)"
            ))
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
        else {
            return;
        };
        let mut next = Instant::now();
        let mut validated = false;
        while let Some(listen) = receiver.recv().await {
            if listen.started_at < 1_033_430_400 {
                continue;
            }
            if !validated {
                tokio::time::sleep_until(next).await;
                if receiver.is_closed() {
                    return;
                }
                let request = client.get(format!("{ROOT}/validate-token"));
                let Ok(response) = send(request, &auth, &mut next).await else {
                    continue;
                };
                match validation(response).await {
                    Some(true) => validated = true,
                    Some(false) => return,
                    None => continue,
                }
            }
            tokio::time::sleep_until(next).await;
            if receiver.is_closed() {
                return;
            }
            let request = client
                .post(format!("{ROOT}/submit-listens"))
                .header("Content-Type", "application/json")
                .body(payload(listen).to_string());
            if let Ok(response) = send(request, &auth, &mut next).await {
                if response.status() == StatusCode::UNAUTHORIZED {
                    return;
                }
            }
        }
    });
    Some(Worker { sender, task })
}

fn authorization(token: &str) -> Option<HeaderValue> {
    if token.is_empty() || !token.bytes().all(|c| c.is_ascii_graphic()) {
        return None;
    }
    HeaderValue::from_str(&format!("Token {token}")).ok()
}

fn payload(listen: Listen) -> Value {
    json!({"listen_type": "single", "payload": [{
        "listened_at": listen.started_at,
        "track_metadata": {
            "artist_name": listen.artist, "track_name": listen.title,
            "additional_info": {"media_player": "Sunder", "submission_client": "Sunder",
                                "submission_client_version": env!("CARGO_PKG_VERSION")}
        }
    }]})
}

async fn validation(mut response: Response) -> Option<bool> {
    let status = response.status();
    if status != StatusCode::OK {
        return (status == StatusCode::UNAUTHORIZED).then_some(false);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > 4_096 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<Value>(&body).ok()?["valid"].as_bool()
}

async fn send(
    request: RequestBuilder,
    auth: &HeaderValue,
    next: &mut Instant,
) -> reqwest::Result<Response> {
    *next = Instant::now() + Duration::from_secs(1);
    let response = request.header("Authorization", auth.clone()).send().await?;
    let headers = response.headers();
    if response.status() == StatusCode::TOO_MANY_REQUESTS
        || headers
            .get("X-RateLimit-Remaining")
            .is_some_and(|v| v == "0")
    {
        let delay = headers
            .get("X-RateLimit-Reset-In")
            .or_else(|| headers.get("Retry-After"))
            .and_then(|value| value.to_str().ok()?.parse::<u32>().ok())
            .unwrap_or(60);
        *next = Instant::now() + Duration::from_secs(u64::from(delay.max(1)));
    }
    Ok(response)
}

#[cfg(test)]
#[tokio::test]
async fn mock_validation_and_rate_limit_response() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    for malformed in ["", "two words", "abc\t", "abc\r\n", "a\0b"] {
        assert!(authorization(malformed).is_none());
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let replies = [
            "200 OK\r\nContent-Length: 14\r\n\r\n{\"valid\":true}",
            "200 OK\r\nContent-Length: 15\r\n\r\n{\"valid\":false}",
            "302 Found\r\nContent-Length: 14\r\n\r\n{\"valid\":true}",
            "429 Too Many Requests\r\nX-RateLimit-Reset-In: 30\r\nContent-Length: 0\r\n\r\n",
        ];
        for (reply, stream) in replies.into_iter().zip(listener.incoming()) {
            let mut stream = stream.unwrap();
            assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
            write!(stream, "HTTP/1.1 {reply}").unwrap();
        }
    });
    let builder = Client::builder().no_proxy().timeout(Duration::from_secs(3));
    let client = builder.build().unwrap();
    let mut next = Instant::now();
    let auth = authorization("12345678-1234-4abc-8def-1234567890ab").unwrap();
    for valid in [Some(true), Some(false), None] {
        assert_eq!(
            validation(send(client.get(&address), &auth, &mut next).await.unwrap()).await,
            valid
        );
    }
    let response = send(client.post(&address), &auth, &mut next).await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(next > Instant::now() + Duration::from_secs(29));
    server.join().unwrap();
}
