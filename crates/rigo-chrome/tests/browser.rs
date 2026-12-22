//! With a real Chrome, skipped where there is none.

use std::time::Duration;

use rigo_chrome::{Browsers, Chrome, TOO_LATE};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// A page that is ready late, and whose address changes.
async fn page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut asked = [0; 4096];
                let size = socket.read(&mut asked).await.unwrap_or(0);
                let body = match std::str::from_utf8(&asked[..size]).unwrap().split(' ').nth(1) {
                    Some("/") => "<script>location.replace('/two')</script>",
                    Some("/two") => "<body><script>fetch('/late').then(a => a.text()).then(a => document.body.append(a))</script>",
                    Some("/late") => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        "done"
                    }
                    _ => "",
                };
                let answer = format!("HTTP/1.1 200 OK\r\ncontent-type: text/html\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len());
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_are_seen_when_they_are_ready() {
    if !rigo_chrome::is_installed() {
        eprintln!("skipped: there is no Chrome");
        return;
    }
    let url = page().await;
    let browsers = Browsers::new(1);
    let look = async |chrome: &mut Chrome| {
        let tab = chrome.open().await?;
        chrome.visit(&tab, &url, (800, 600)).await?;
        let said = chrome.ask(&tab, "document.body.innerText + innerWidth").await?;
        assert!(chrome.ask(&tab, "none.none").await.is_err());
        let picture = chrome.picture(&tab).await?;
        chrome.close(tab).await?;
        Ok((said, picture))
    };
    for _ in 0..2 {
        let (said, picture) = browsers.with(false, Duration::from_secs(30), look).await.unwrap();
        assert_eq!(said, "done800");
        assert!(picture.starts_with(b"\x89PNG"));
    }
    let nowhere = async |chrome: &mut Chrome| {
        let tab = chrome.open().await?;
        chrome.visit(&tab, "http://127.0.0.1:9/", (800, 600)).await
    };
    let why = browsers.with(false, Duration::from_secs(30), nowhere).await.unwrap_err();
    assert!(why.contains("ERR_"), "{why}");
    let stuck = async |chrome: &mut Chrome| {
        let tab = chrome.open().await?;
        chrome.ask(&tab, "for (;;);").await.map(|_| ())
    };
    assert_eq!(browsers.with(false, Duration::from_secs(3), stuck).await.unwrap_err(), TOO_LATE);
    assert!(browsers.with(false, Duration::from_secs(30), look).await.is_ok());
    browsers.stop().await;
}
