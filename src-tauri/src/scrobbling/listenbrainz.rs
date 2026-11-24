use super::Listen;
use reqwest::{header::HeaderValue, Client, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

const ROOT: &str = "https://api.listenbrainz.org/1";

pub(super) fn start(token: &str) -> Option<mpsc::Sender<Listen>> {
    let mut auth = authorization(token)?;
    auth.set_sensitive(true);
    let (sender, mut receiver) = mpsc::channel(16);
    tauri::async_runtime::spawn(async move {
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
            if !validated {
                let Ok(response) = send(
                    client.get(format!("{ROOT}/validate-token")),
                    &auth,
                    &mut next,
                )
                .await
                else {
                    continue;
                };
                match validation(response).await {
                    Some(true) => validated = true,
                    Some(false) => return,
                    None => continue,
                }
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
    Some(sender)
}

fn authorization(token: &str) -> Option<HeaderValue> {
    if token.is_empty() || !token.bytes().all(|c| c.is_ascii_alphanumeric()) {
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

async fn validation(response: Response) -> Option<bool> {
    if response.status() == StatusCode::UNAUTHORIZED {
        return Some(false);
    }
    let bytes = response.error_for_status().ok()?.bytes().await.ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?["valid"].as_bool()
}

async fn send(
    request: RequestBuilder,
    auth: &HeaderValue,
    next: &mut Instant,
) -> reqwest::Result<Response> {
    tokio::time::sleep_until(*next).await;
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
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    assert!(authorization("").is_none());
    assert!(authorization("abc\n").is_none());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (reply, stream) in [
            "200 OK\r\nContent-Length: 14\r\n\r\n{\"valid\":true}",
            "200 OK\r\nContent-Length: 15\r\n\r\n{\"valid\":false}",
            "429 Too Many Requests\r\nX-RateLimit-Reset-In: 30\r\nContent-Length: 0\r\n\r\n",
        ]
        .into_iter()
        .zip(listener.incoming())
        {
            let mut stream = stream.unwrap();
            assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
            write!(stream, "HTTP/1.1 {reply}").unwrap();
        }
    });
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let mut next = Instant::now();
    let auth = authorization("test").unwrap();
    for valid in [true, false] {
        assert_eq!(
            validation(send(client.get(&address), &auth, &mut next).await.unwrap()).await,
            Some(valid)
        );
    }
    let response = send(client.post(&address), &auth, &mut next).await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(next > Instant::now() + Duration::from_secs(29));
    server.join().unwrap();
}
