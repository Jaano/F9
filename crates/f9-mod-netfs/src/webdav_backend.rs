//! `WebDAV` / `WebDAVs` backend over `reqwest` + `rustls`, with Basic authentication.

use std::convert::Infallible;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use f9_contracts::{
    CompactString, NetFsProtocol, PanelCapabilities, PanelEntry, PanelError, PanelResult,
    TransferObserver,
};
use http_body::{Body, Frame, SizeHint};
use percent_encoding::percent_decode_str;
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use tokio::sync::mpsc;

use crate::backend::{
    NetFsBackend, NetFsConsoleLog, NetFsTarget, ensure_local_parent, map_io_err,
    normalize_remote_path, remote_panel_capabilities,
};
use crate::link::{Connect, Failure, Link, Progress, Timeouts, block_on, step, within};

const IO_CHUNK: usize = 64 * 1024;

const PROPFIND_BODY: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
     <D:propfind xmlns:D=\"DAV:\"><D:allprop/></D:propfind>";

/// The `WebDAV` requests F9 makes against one server.
#[derive(Debug, Clone)]
struct DavClient {
    http: reqwest::Client,
    base: Url,
    auth: Option<(String, Option<String>)>,
    timeouts: Timeouts,
}

/// One `response` of a `PROPFIND` answer.
struct DavItem {
    /// Decoded server path without a trailing slash.
    path: String,
    is_dir: bool,
    size: u64,
}

impl DavClient {
    /// The address of `path`, with every name encoded.
    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut segments) = url.path_segments_mut() {
            segments
                .clear()
                .extend(path.split('/').filter(|name| !name.is_empty()));
        }
        url
    }

    fn request(&self, method: &[u8], path: &str) -> Result<RequestBuilder, Failure> {
        let method = Method::from_bytes(method)
            .map_err(|e| Failure::Refused(PanelError::Io(e.to_string())))?;
        let request = self.http.request(method, self.url(path));
        Ok(match &self.auth {
            Some((user, password)) => request.basic_auth(user, password.as_ref()),
            None => request,
        })
    }

    /// An answer that is not a success is the server's refusal.
    fn accept(response: reqwest::Result<Response>, what: &str) -> Result<Response, Failure> {
        let response = response.map_err(|e| Failure::Lost(format!("{what}: {e}")))?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(Failure::Refused(PanelError::Io(format!(
                "{what}: server answered {}",
                response.status()
            ))))
        }
    }

    async fn send(&self, request: RequestBuilder, what: &str) -> Result<Response, Failure> {
        let response = within(self.timeouts.request, what, request.send()).await?;
        Self::accept(response, what)
    }

    /// The whole body, however long it takes while it keeps arriving.
    async fn text(&self, mut response: Response, what: &str) -> Result<String, Failure> {
        let mut body = Vec::new();
        while let Some(chunk) = step(self.timeouts.stall, None, what, response.chunk())
            .await?
            .map_err(|e| Failure::Lost(format!("{what}: {e}")))?
        {
            body.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    /// Sends a request that changes the server, where `207` reports the members that failed.
    async fn change(&self, request: RequestBuilder, what: &str) -> Result<(), Failure> {
        let response = self.send(request, what).await?;
        if response.status() != StatusCode::MULTI_STATUS {
            return Ok(());
        }
        let body = self.text(response, what).await?;
        let refused =
            |reason: String| Failure::Refused(PanelError::Io(format!("{what}: {reason}")));
        let document = roxmltree::Document::parse(&body).map_err(|e| refused(e.to_string()))?;
        let failed = document
            .descendants()
            .filter(|node| node.has_tag_name(("DAV:", "status")))
            .filter_map(|node| node.text())
            .find(|status| !status.split_whitespace().any(|word| word.starts_with('2')));
        failed.map_or(Ok(()), |status| {
            Err(refused(format!("server answered {status}")))
        })
    }

    fn propfind(&self, path: &str, depth: u8) -> Result<RequestBuilder, Failure> {
        Ok(self
            .request(b"PROPFIND", path)?
            .header("depth", depth.to_string())
            .header("content-type", "text/xml; charset=\"utf-8\"")
            .body(PROPFIND_BODY))
    }

    /// Properties of `path` (`depth` 0), or of it and its members (`depth` 1).
    async fn list(&self, path: &str, depth: u8, what: &str) -> Result<Vec<DavItem>, Failure> {
        let request = self.propfind(path, depth)?;
        let response = self.send(request, what).await?;
        let body = self.text(response, what).await?;
        parse_multistatus(&body)
            .map_err(|e| Failure::Refused(PanelError::Io(format!("{what}: {e}"))))
    }
}

/// A server path or address as a plain path without a trailing slash.
fn plain_path(href: &str) -> String {
    let path = Url::parse(href).map_or_else(|_| href.to_owned(), |url| url.path().to_owned());
    percent_decode_str(&path)
        .decode_utf8_lossy()
        .trim_end_matches('/')
        .to_owned()
}

fn parse_multistatus(body: &str) -> Result<Vec<DavItem>, String> {
    let document = roxmltree::Document::parse(body).map_err(|e| e.to_string())?;
    Ok(document
        .descendants()
        .filter(|node| node.has_tag_name(("DAV:", "response")))
        .filter_map(|response| {
            let property = |name| {
                response
                    .descendants()
                    .find(|node| node.has_tag_name(("DAV:", name)))
            };
            Some(DavItem {
                path: plain_path(property("href")?.text()?.trim()),
                is_dir: property("collection").is_some(),
                size: property("getcontentlength")
                    .and_then(|node| node.text()?.trim().parse().ok())
                    .unwrap_or(0),
            })
        })
        .collect())
}

/// Everything needed to make a new client, which drops the pooled connections.
struct DavRoute {
    base: Url,
    auth: Option<(String, Option<String>)>,
    timeouts: Timeouts,
}

#[allow(
    clippy::unused_async_trait_impl,
    reason = "the trait asks for a future"
)]
impl Connect for DavRoute {
    type Connection = DavClient;

    async fn open(&self) -> PanelResult<DavClient> {
        let http = reqwest::Client::builder()
            .connect_timeout(self.timeouts.connect)
            .tcp_keepalive(self.timeouts.keepalive)
            .build()
            .map_err(|e| PanelError::Io(format!("WebDAV client build failed: {e}")))?;
        Ok(DavClient {
            http,
            base: self.base.clone(),
            auth: self.auth.clone(),
            timeouts: self.timeouts,
        })
    }

    async fn answers(&self, client: &DavClient) -> bool {
        let Ok(request) = client.propfind("/", 0) else {
            return false;
        };
        // Any answer, a refusal included, shows that the server is there.
        matches!(
            within(self.timeouts.probe(), "WebDAV", request.send()).await,
            Ok(Ok(_))
        )
    }
}

/// A request body fed by the thread that reads the file, so that the upload shows its progress.
struct ChannelBody {
    chunks: mpsc::Receiver<Bytes>,
    left: u64,
}

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.chunks.poll_recv(cx).map(|chunk| {
            chunk.map(|chunk| {
                self.left = self.left.saturating_sub(chunk.len() as u64);
                Ok(Frame::data(chunk))
            })
        })
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

async fn upload(
    client: &DavClient,
    src: &Path,
    remote: &str,
    size: u64,
    progress: &Progress<'_>,
) -> Result<(), Failure> {
    let what = format!("WebDAV PUT '{remote}'");
    let timeouts = client.timeouts;
    let observer = progress.observer();
    let mut file = File::open(src)
        .map_err(|e| Failure::Refused(map_io_err(e)))?
        .take(size);
    let (chunks, receiver) = mpsc::channel(2);
    let body = reqwest::Body::wrap(ChannelBody {
        chunks: receiver,
        left: size,
    });
    let mut response = pin!(client.request(b"PUT", remote)?.body(body).send());
    let mut sent = 0_u64;
    let mut early = None;
    let mut buf = vec![0_u8; IO_CHUNK];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| Failure::Refused(map_io_err(e)))?;
        if n == 0 {
            break;
        }
        let chunk = Bytes::copy_from_slice(&buf[..n]);
        tokio::select! {
            biased;
            // A server may answer before it has read everything.
            answer = &mut response => {
                early = Some(answer);
                break;
            }
            queued = step(timeouts.stall, observer, &what, chunks.send(chunk)) => {
                if queued?.is_err() {
                    break;
                }
                sent += n as u64;
                progress.reached(sent);
            }
        }
    }
    drop(chunks);
    let answer = match early {
        Some(answer) => answer,
        None => {
            step(
                timeouts.stall.max(timeouts.request),
                observer,
                &what,
                response,
            )
            .await?
        }
    };
    DavClient::accept(answer, &what).map(|_| ())
}

/// Async `WebDAV` / `WebDAVs` backend (zero OpenSSL).
pub struct WebDavBackend {
    link: Link<DavRoute>,
    protocol: NetFsProtocol,
    host: String,
    server_key: String,
    home_dir: String,
    console: Arc<NetFsConsoleLog>,
}

impl std::fmt::Debug for WebDavBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebDavBackend")
            .field("protocol", &self.protocol)
            .field("host", &self.host)
            .field("home_dir", &self.home_dir)
            .finish_non_exhaustive()
    }
}

impl WebDavBackend {
    pub fn connect(target: &NetFsTarget, console: Arc<NetFsConsoleLog>) -> PanelResult<Self> {
        let http_scheme = if target.protocol == NetFsProtocol::WebDavs {
            "https"
        } else {
            "http"
        };
        let port = target.effective_port();
        let host_url = format!("{http_scheme}://{}:{port}", target.host);
        let route = DavRoute {
            base: Url::parse(&host_url)
                .map_err(|e| PanelError::Io(format!("WebDAV client build failed: {e}")))?,
            auth: target
                .username
                .clone()
                .map(|user| (user, Some(target.password.clone().unwrap_or_default()))),
            timeouts: target.timeouts,
        };
        let client = block_on(route.open())?;

        let cur_dir = normalize_remote_path("/", &target.remote_path);
        console.push(format!("WebDAV connected to {host_url}{cur_dir}"));

        Ok(Self {
            link: Link::new(route, client, Arc::clone(&console)),
            protocol: target.protocol,
            host: target.host.clone(),
            server_key: target.server_key(),
            home_dir: cur_dir,
            console,
        })
    }
}

impl NetFsBackend for WebDavBackend {
    fn protocol(&self) -> NetFsProtocol {
        self.protocol
    }

    fn display_host(&self) -> String {
        self.host.clone()
    }

    fn server_key(&self) -> Option<String> {
        Some(self.server_key.clone())
    }

    fn capabilities(&self) -> PanelCapabilities {
        remote_panel_capabilities(false)
    }

    fn home_dir(&self) -> String {
        self.home_dir.clone()
    }

    fn check_dir(&self, dir: &str) -> PanelResult<()> {
        // Verify directory exists via PROPFIND Depth::Number(0)
        block_on(self.link.repeatable(async |client| {
            let what = format!("WebDAV PROPFIND '{dir}'");
            client
                .list(dir, 0, &what)
                .await
                .map_err(|failure| match failure {
                    Failure::Refused(e) => Failure::Refused(PanelError::NotFound(e.to_string())),
                    lost @ Failure::Lost(_) => lost,
                })?;
            Ok(())
        }))
    }

    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>> {
        let norm_dir = normalize_remote_path("/", dir);
        let items = block_on(self.link.repeatable(async |client| {
            client
                .list(&norm_dir, 1, &format!("WebDAV LIST '{norm_dir}'"))
                .await
        }))?;

        let own_path = norm_dir.trim_end_matches('/');
        let mut entries: Vec<PanelEntry> = items
            .into_iter()
            .filter(|item| item.path != own_path && !item.path.is_empty())
            .filter_map(|item| {
                let name = item.path.rsplit('/').next()?;
                (!name.is_empty()).then(|| PanelEntry {
                    name: name.into(),
                    size: if item.is_dir { 0 } else { item.size },
                    mode: if item.is_dir { 0o755 } else { 0o644 },
                    is_dir: item.is_dir,
                    is_hidden: name.starts_with('.'),
                    owner: CompactString::default(),
                    ..PanelEntry::default()
                })
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        ensure_local_parent(local_dest)?;
        self.console.push(format!(
            "WebDAV GET {remote_path} -> {}",
            local_dest.display()
        ));
        let progress = Progress::new(observer);
        let started = std::cell::Cell::new(false);
        let copied = block_on(self.link.repeatable(async |client| {
            let what = format!("WebDAV GET '{remote_path}'");
            let stall = client.timeouts.stall;
            let request = client.request(b"GET", remote_path)?;
            let mut response = client.send(request, &what).await?;
            if let Some(obs) = observer
                && !started.replace(true)
            {
                let total = response.content_length().unwrap_or(0);
                obs.on_file_start(remote_path, &local_dest.display().to_string(), total);
            }
            let mut out = File::create(local_dest).map_err(|e| Failure::Refused(map_io_err(e)))?;
            let mut copied = 0_u64;
            while let Some(chunk) = step(stall, observer, &what, response.chunk())
                .await?
                .map_err(|e| Failure::Lost(format!("{what}: {e}")))?
            {
                out.write_all(&chunk)
                    .map_err(|e| Failure::Refused(map_io_err(e)))?;
                copied += chunk.len() as u64;
                progress.reached(copied);
            }
            Ok(copied)
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(copied);
        }
        Ok(())
    }

    fn upload_file(
        &self,
        local_src: &Path,
        remote_path: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        self.console.push(format!(
            "WebDAV PUT {} -> {remote_path}",
            local_src.display()
        ));
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let size = fs::metadata(local_src).map_err(map_io_err)?.len();
        if let Some(obs) = observer {
            obs.on_file_start(&local_src.display().to_string(), remote_path, size);
        }
        let progress = Progress::new(observer);
        block_on(
            self.link
                .once(async |client| upload(client, local_src, remote_path, size, &progress).await),
        )?;
        if let Some(obs) = observer {
            obs.on_file_complete(size);
        }
        Ok(())
    }

    fn mkdir(&self, remote_path: &str) -> PanelResult<()> {
        block_on(self.link.once(async |client| {
            let request = client.request(b"MKCOL", remote_path)?;
            client
                .change(request, &format!("WebDAV MKCOL '{remote_path}'"))
                .await
        }))
    }

    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()> {
        block_on(self.link.once(async |client| {
            let request = client
                .request(b"MOVE", old_path)?
                .header("destination", client.url(new_path).as_str());
            client
                .change(
                    request,
                    &format!("WebDAV MOVE '{old_path}' -> '{new_path}'"),
                )
                .await
        }))
    }

    fn delete(&self, remote_path: &str, _is_dir: bool) -> PanelResult<()> {
        block_on(self.link.once(async |client| {
            let request = client.request(b"DELETE", remote_path)?;
            client
                .change(request, &format!("WebDAV DELETE '{remote_path}'"))
                .await
        }))
    }
}
