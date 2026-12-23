//! A small HTTP server for tests that can misbehave on purpose.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

/// What the server does with one request.
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: Vec<u8>,
    /// Close the connection after this many body bytes.
    pub(crate) cut_after: Option<usize>,
    /// Pause before each 16 KB.
    pub(crate) pace: Duration,
}

impl Answer {
    pub(crate) fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
            cut_after: None,
            pace: Duration::ZERO,
        }
    }

    /// The asked range of `content`, as a server that supports ranges sends it.
    pub(crate) fn range(content: &[u8], range: Option<(u64, u64)>) -> Self {
        let (first, last) = range.expect("a range was asked for");
        let last = last.min(content.len() as u64 - 1);
        Self {
            headers: vec![(
                "Content-Range",
                format!("bytes {first}-{last}/{}", content.len()),
            )],
            body: content[first as usize..=last as usize].to_vec(),
            ..Self::status(206)
        }
    }

    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }

    pub(crate) fn cut_after(mut self, bytes: usize) -> Self {
        self.cut_after = Some(bytes);
        self
    }

    pub(crate) fn paced(mut self, pace: Duration) -> Self {
        self.pace = pace;
        self
    }
}

pub(crate) struct Request {
    /// Counts all requests from 0.
    pub(crate) number: usize,
    pub(crate) path: String,
    pub(crate) range: Option<(u64, u64)>,
}

pub(crate) struct Server {
    pub(crate) url: String,
    pub(crate) requests: Arc<AtomicUsize>,
    pub(crate) connections: Arc<AtomicUsize>,
}

impl Server {
    pub(crate) fn start(answer: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        let answer = Arc::new(answer);
        let (counted, opened) = (Arc::clone(&requests), Arc::clone(&connections));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                opened.fetch_add(1, Ordering::SeqCst);
                let (answer, counted) = (Arc::clone(&answer), Arc::clone(&counted));
                thread::spawn(move || serve(&stream, &*answer, &counted));
            }
        });
        Self {
            url,
            requests,
            connections,
        }
    }

    pub(crate) fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

fn serve(stream: &TcpStream, answer: &dyn Fn(&Request) -> Answer, counted: &AtomicUsize) {
    stream.set_nodelay(true).unwrap();
    let mut reader = BufReader::new(stream);
    let mut writer = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split(' ').nth(1).unwrap_or("/").to_owned();
        let mut range = None;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            if header == "\r\n" {
                break;
            }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("range: bytes=") {
                let (first, last) = value.trim().split_once('-').unwrap();
                range = Some((first.parse().unwrap(), last.parse().unwrap()));
            }
        }
        let request = Request {
            number: counted.fetch_add(1, Ordering::SeqCst),
            path,
            range,
        };
        let answer = answer(&request);
        let mut head = format!(
            "HTTP/1.1 {} X\r\nContent-Length: {}\r\n",
            answer.status,
            answer.body.len()
        );
        for (name, value) in &answer.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let body = &answer.body[..answer.cut_after.unwrap_or(answer.body.len())];
        if writer.write_all(head.as_bytes()).is_err() {
            return;
        }
        for chunk in body.chunks(16 * 1024) {
            if !answer.pace.is_zero() {
                thread::sleep(answer.pace);
            }
            if writer.write_all(chunk).is_err() {
                return;
            }
        }
        if answer.cut_after.is_some() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
    }
}

pub(crate) fn content(size: usize) -> Arc<Vec<u8>> {
    // Not periodic in the piece size, so a misplaced piece shows.
    Arc::new(
        (0..size)
            .map(|index| (index * 31 + index / 251) as u8)
            .collect(),
    )
}
