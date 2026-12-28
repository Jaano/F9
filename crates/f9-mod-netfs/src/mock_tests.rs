#![allow(clippy::unused_async_trait_impl, clippy::assert_is_empty)]
//! Embedded loopback integration tests for `f9-mod-netfs` across:
//! - `file://` backend + URL/site parsing + Keychain secret lookup
//! - Mock `WebDAV` HTTP/1.1 server (`PROPFIND`/`PUT`/`GET`/`MKCOL`/`MOVE`/`DELETE`)
//! - Mock FTP server (`USER`/`PASS`/`PASV`/`LIST`/`STOR`/`RETR`/`MKD`/`DELE`)
//! - Mock ADB daemon (`host:devices`, `host:transport`, `shell`, `sync` `RECV`/`SEND`)
//! - Real `russh` + `russh_sftp` loopback SFTP server handshake + file transfer

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use f9_contracts::{
    LinkType, NetFsProtocol, NetFsSite, PanelError, PanelSession, TransferObserver,
};

use crate::{
    KeyPassphrase, KeychainSecretProvider, NetFsBackend, NetFsConsoleLog, NetFsTarget, SftpBackend,
    SftpConnectOutcome, Timeouts, connect_site, connect_target, connect_url, parse_adb_ls_la,
    record_known_host, register_keychain_provider,
};

struct CancelObserver {
    cancelled: AtomicBool,
}

impl TransferObserver for CancelObserver {
    fn on_scan(&self, _path: &str) {}
    fn on_total_ready(&self, _total_bytes: u64, _total_files: usize) {}
    fn on_file_start(&self, _source: &str, _destination: &str, _file_size: u64) {}
    fn on_bytes_transferred(&self, _delta: u64) {}
    fn on_file_complete(&self, _file_size: u64) {}
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

static SECRETS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

struct MockKeychain;

impl KeychainSecretProvider for MockKeychain {
    fn read_secret(&self, account: &str) -> Option<String> {
        SECRETS.lock().expect("keychain").get(account).cloned()
    }

    fn store_secret(&self, account: &str, secret: &str) {
        SECRETS
            .lock()
            .expect("keychain")
            .insert(account.to_owned(), secret.to_owned());
    }
}

fn use_mock_keychain() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| register_keychain_provider(Arc::new(MockKeychain)));
}

#[test]
fn file_url_backend_url_parsing_and_keychain_secrets_work() {
    use_mock_keychain();
    MockKeychain.store_secret("netfs:lab", "secret-pw");

    let site = NetFsSite {
        name: "lab".to_owned(),
        protocol: NetFsProtocol::Sftp,
        host: "srv.local".to_owned(),
        port: Some(2222),
        username: Some("alice".to_owned()),
        remote_path: "/srv".to_owned(),
        pinned: true,
        keychain_account: Some("netfs:lab".to_owned()),
    };
    let target = NetFsTarget::from_site(&site);
    assert_eq!(target.password, None);
    assert_eq!(
        target.with_saved_secret().password.as_deref(),
        Some("secret-pw")
    );
    assert_eq!(target.server_key(), "sftp://alice@srv.local:2222");

    let parsed = NetFsTarget::parse_url("net:webdavs://bob@dav.example.com:8443/files")
        .expect("parse net:webdavs");
    assert_eq!(parsed.protocol, NetFsProtocol::WebDavs);
    assert_eq!(parsed.effective_port(), 8443);
    assert_eq!(parsed.remote_path, "/files");

    let aliases = ["box".to_owned()];
    let typed = NetFsTarget::parse_address(" me@box:srv/app ", &aliases).expect("alias");
    assert_eq!(typed.protocol, NetFsProtocol::Sftp);
    assert_eq!(typed.server_key(), "sftp://me@box");
    assert_eq!(typed.remote_path, "/srv/app");
    assert!(NetFsTarget::parse_address("other", &aliases).is_err());
    let url = NetFsTarget::parse_address("ftp://box/", &[]).expect("url");
    assert_eq!(url.protocol, NetFsProtocol::Ftp);

    // Live file:// NetFS session round-trip
    let base = std::env::temp_dir().join(format!("f9-netfs-file-{}", std::process::id()));
    let remote_root = base.join("remote");
    let local_src = base.join("src");
    let local_dst = base.join("dst");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&remote_root).expect("mkdir remote");
    fs::create_dir_all(&local_src).expect("mkdir src");
    fs::write(local_src.join("upload.txt"), b"netfs file payload").expect("write upload");

    let site_file = NetFsSite {
        name: "local-url".to_owned(),
        protocol: NetFsProtocol::File,
        host: "localhost".to_owned(),
        port: None,
        username: None,
        remote_path: remote_root.display().to_string(),
        pinned: false,
        keychain_account: None,
    };
    let session = connect_site(&site_file).expect("connect file:// site");
    session
        .upload(&local_src, &["upload.txt".to_owned()], false, None)
        .expect("upload");
    assert!(
        session
            .list_directory()
            .expect("list")
            .iter()
            .any(|e| e.name == "upload.txt")
    );
    session.make_directory("sub").expect("mkdir sub");
    session.rename("upload.txt", "renamed.txt").expect("rename");
    session
        .create_link("renamed.txt", "alias.lnk", LinkType::SymlinkRelative)
        .expect("symlink");
    session
        .download(&["renamed.txt".to_owned()], &local_dst, false, None)
        .expect("download");
    assert_eq!(
        fs::read(local_dst.join("renamed.txt")).expect("read downloaded"),
        b"netfs file payload"
    );

    // Verify cancellation is respected
    let obs = CancelObserver {
        cancelled: AtomicBool::new(true),
    };
    assert!(matches!(
        session.download(&["renamed.txt".to_owned()], &local_dst, false, Some(&obs)),
        Err(PanelError::Cancelled)
    ));

    session
        .delete(&["renamed.txt".to_owned(), "alias.lnk".to_owned()], None)
        .expect("delete");
    assert!(!session.console_log().is_empty());

    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn mock_webdav_server_supports_list_put_get_mkcol_and_delete() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock webdav");
    let port = listener.local_addr().expect("addr").port();
    let files: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let dirs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));

    let f_srv = Arc::clone(&files);
    let d_srv = Arc::clone(&dirs);
    let stop_srv = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let mut req_buf = Vec::new();
            let mut tmp = [0_u8; 4096];
            let header_end = loop {
                let Ok(n) = stream.read(&mut tmp) else {
                    break None;
                };
                if n == 0 {
                    break None;
                }
                req_buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(pos + 4);
                }
            };
            let Some(hdr_end) = header_end else {
                continue;
            };
            let hdr_text = String::from_utf8_lossy(&req_buf[..hdr_end]).into_owned();
            let mut lines = hdr_text.lines();
            let first_line = lines.next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("/").to_owned();
            let destination = hdr_text.lines().find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case("destination")
                    .then(|| {
                        value[value.find("//")? + 2..]
                            .find('/')
                            .map(|at| value[value.find("//").unwrap_or(0) + 2 + at..].to_owned())
                    })
                    .flatten()
            });
            let content_len: usize = lines
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while req_buf.len() < hdr_end + content_len {
                let Ok(n) = stream.read(&mut tmp) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
            }
            let body = req_buf[hdr_end..hdr_end + content_len].to_vec();

            match method {
                "PUT" => {
                    f_srv.lock().expect("lock").insert(path, body);
                    let _ = stream.write_all(
                        b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                "MKCOL" => {
                    d_srv.lock().expect("lock").push(path);
                    let _ = stream.write_all(
                        b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                "MOVE" => {
                    let mut files = f_srv.lock().expect("lock");
                    if let (Some(data), Some(to)) = (files.remove(&path), destination) {
                        files.insert(to, data);
                    }
                    let _ = stream.write_all(
                        b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                "DELETE" => {
                    f_srv.lock().expect("lock").remove(&path);
                    let _ = stream.write_all(
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                "GET" => {
                    if let Some(data) = f_srv.lock().expect("lock").get(&path).cloned() {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.write_all(&data);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                "PROPFIND" => {
                    let mut xml = String::from(
                        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">\
                         <D:response><D:href>/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                    );
                    for (k, v) in f_srv.lock().expect("lock").iter() {
                        let _ = write!(
                            xml,
                            "<D:response><D:href>{k}</D:href><D:propstat><D:prop>\
                             <D:resourcetype/><D:getcontentlength>{}</D:getcontentlength>\
                             <D:getlastmodified>Mon, 14 Dec 2026 12:00:00 GMT</D:getlastmodified>\
                             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                            v.len()
                        );
                    }
                    for d in d_srv.lock().expect("lock").iter() {
                        let _ = write!(
                            xml,
                            "<D:response><D:href>{d}/</D:href><D:propstat><D:prop>\
                             <D:resourcetype><D:collection/></D:resourcetype>\
                             <D:getlastmodified>Mon, 14 Dec 2026 12:00:00 GMT</D:getlastmodified>\
                             </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                        );
                    }
                    xml.push_str("</D:multistatus>");
                    let resp = format!(
                        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{xml}",
                        xml.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                _ => {
                    let _ = stream.write_all(
                        b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        }
    });

    let base = std::env::temp_dir().join(format!("f9-webdav-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("mkdir");
    fs::write(base.join("doc.txt"), b"hello webdav").expect("write doc.txt");

    let session =
        connect_url(&format!("webdav://alice:pass@127.0.0.1:{port}/")).expect("connect webdav");
    session
        .upload(&base, &["doc.txt".to_owned()], false, None)
        .expect("webdav upload");
    session.make_directory("docs").expect("webdav mkcol");
    // A name whose characters have a meaning in an address.
    fs::write(base.join("a #1?.txt"), b"odd name").expect("write odd name");
    session
        .upload(&base, &["a #1?.txt".to_owned()], false, None)
        .expect("webdav upload odd name");
    session
        .rename("a #1?.txt", "b 50%.txt")
        .expect("webdav rename");

    let entries = session.list_directory().expect("webdav list");
    assert!(entries.iter().any(|e| e.name == "doc.txt" && !e.is_dir));
    assert!(entries.iter().any(|e| e.name == "docs" && e.is_dir));
    assert!(
        entries.iter().any(|e| e.name == "b 50%.txt" && e.size == 8),
        "{entries:?}"
    );
    assert!(!entries.iter().any(|e| e.name == "a #1?.txt"));

    let dl_dir = base.join("dl");
    session
        .download(
            &["doc.txt".to_owned(), "b 50%.txt".to_owned()],
            &dl_dir,
            false,
            None,
        )
        .expect("webdav download");
    assert_eq!(
        fs::read(dl_dir.join("b 50%.txt")).expect("read odd name"),
        b"odd name"
    );
    assert_eq!(
        fs::read(dl_dir.join("doc.txt")).expect("read webdav dl"),
        b"hello webdav"
    );

    session
        .delete(&["doc.txt".to_owned()], None)
        .expect("webdav delete");
    assert!(
        !session
            .list_directory()
            .expect("list after delete")
            .iter()
            .any(|e| e.name == "doc.txt")
    );

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn mock_ftp_server_supports_login_list_stor_retr_and_delete() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock ftp");
    let port = listener.local_addr().expect("addr").port();
    let files: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let f_srv = Arc::clone(&files);

    let handle = thread::spawn(move || {
        let Ok((mut ctrl, _)) = listener.accept() else {
            return;
        };
        let _ = ctrl.write_all(b"220 F9 Mock FTP Ready\r\n");
        let mut data_listener: Option<TcpListener> = None;
        let mut line_buf = Vec::new();
        let mut byte = [0_u8; 1];

        loop {
            line_buf.clear();
            let got_line = loop {
                match ctrl.read(&mut byte) {
                    Ok(0) | Err(_) => break false,
                    Ok(_) => {
                        if byte[0] == b'\n' {
                            break true;
                        }
                        if byte[0] != b'\r' {
                            line_buf.push(byte[0]);
                        }
                    }
                }
            };
            if !got_line {
                break;
            }
            let cmd_line = String::from_utf8_lossy(&line_buf).into_owned();
            let mut parts = cmd_line.splitn(2, ' ');
            let verb = parts.next().unwrap_or("").to_ascii_uppercase();
            let arg = parts.next().unwrap_or("").trim().to_owned();

            match verb.as_str() {
                "USER" => {
                    let _ = ctrl.write_all(b"331 Password required\r\n");
                }
                "PASS" => {
                    let _ = ctrl.write_all(b"230 Logged in\r\n");
                }
                "TYPE" => {
                    let _ = ctrl.write_all(b"200 Type set\r\n");
                }
                "PWD" => {
                    let _ = ctrl.write_all(b"257 \"/\" is current directory\r\n");
                }
                "EPSV" => {
                    let dl = TcpListener::bind("127.0.0.1:0").expect("bind data");
                    let dp = dl.local_addr().expect("addr").port();
                    data_listener = Some(dl);
                    let _ = ctrl.write_all(
                        format!("229 Entering Extended Passive Mode (|||{dp}|)\r\n").as_bytes(),
                    );
                }
                "PASV" => {
                    let dl = TcpListener::bind("127.0.0.1:0").expect("bind data");
                    let dp = dl.local_addr().expect("addr").port();
                    data_listener = Some(dl);
                    let _ = ctrl.write_all(
                        format!(
                            "227 Entering Passive Mode (127,0,0,1,{},{})\r\n",
                            dp >> 8,
                            dp & 0xFF
                        )
                        .as_bytes(),
                    );
                }
                "SIZE" => {
                    let key = arg.trim_start_matches('/').to_owned();
                    if let Some(data) = f_srv.lock().expect("lock").get(&key) {
                        let _ = ctrl.write_all(format!("213 {}\r\n", data.len()).as_bytes());
                    } else {
                        let _ = ctrl.write_all(b"550 File not found\r\n");
                    }
                }
                "LIST" => {
                    let _ = ctrl.write_all(b"150 Opening data connection\r\n");
                    if let Some(dl) = data_listener.take() {
                        if let Ok((mut ds, _)) = dl.accept() {
                            for (name, data) in f_srv.lock().expect("lock").iter() {
                                let row = format!(
                                    "-rw-r--r-- 1 user group {} Dec 14 12:00 {name}\r\n",
                                    data.len()
                                );
                                let _ = ds.write_all(row.as_bytes());
                            }
                        }
                    }
                    let _ = ctrl.write_all(b"226 Transfer complete\r\n");
                }
                "STOR" => {
                    let key = arg.trim_start_matches('/').to_owned();
                    let _ = ctrl.write_all(b"150 Ok to send data\r\n");
                    if let Some(dl) = data_listener.take() {
                        if let Ok((mut ds, _)) = dl.accept() {
                            let mut payload = Vec::new();
                            let _ = ds.read_to_end(&mut payload);
                            f_srv.lock().expect("lock").insert(key, payload);
                        }
                    }
                    let _ = ctrl.write_all(b"226 Transfer complete\r\n");
                }
                "RETR" => {
                    let key = arg.trim_start_matches('/').to_owned();
                    let payload = f_srv.lock().expect("lock").get(&key).cloned();
                    if let Some(data) = payload {
                        let _ = ctrl.write_all(b"150 Opening binary data connection\r\n");
                        if let Some(dl) = data_listener.take() {
                            if let Ok((mut ds, _)) = dl.accept() {
                                let _ = ds.write_all(&data);
                            }
                        }
                        let _ = ctrl.write_all(b"226 Transfer complete\r\n");
                    } else {
                        let _ = ctrl.write_all(b"550 Not found\r\n");
                    }
                }
                "DELE" => {
                    let key = arg.trim_start_matches('/').to_owned();
                    f_srv.lock().expect("lock").remove(&key);
                    let _ = ctrl.write_all(b"250 Deleted\r\n");
                }
                "QUIT" => {
                    let _ = ctrl.write_all(b"221 Bye\r\n");
                    break;
                }
                _ => {
                    let _ = ctrl.write_all(b"200 OK\r\n");
                }
            }
        }
    });

    let base = std::env::temp_dir().join(format!("f9-ftp-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("mkdir");
    fs::write(base.join("readme.txt"), b"hello suppaftp").expect("write readme");

    let session = connect_url(&format!("ftp://tester:pw@127.0.0.1:{port}/")).expect("connect ftp");
    session
        .upload(&base, &["readme.txt".to_owned()], false, None)
        .expect("ftp upload");
    let entries = session.list_directory().expect("ftp list");
    assert!(entries.iter().any(|e| e.name == "readme.txt"));

    let dl = base.join("dl");
    session
        .download(&["readme.txt".to_owned()], &dl, false, None)
        .expect("ftp download");
    assert_eq!(
        fs::read(dl.join("readme.txt")).expect("read ftp dl"),
        b"hello suppaftp"
    );

    session
        .delete(&["readme.txt".to_owned()], None)
        .expect("ftp delete");
    drop(session);
    let _ = handle.join();
    let _ = fs::remove_dir_all(&base);
}

#[test]
#[allow(clippy::too_many_lines)]
fn mock_adb_server_lists_and_runs_shell_without_adb_binary() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock adb");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let synced_files: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let synced_srv = Arc::clone(&synced_files);

    let handle = thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            loop {
                let mut len_hdr = [0_u8; 4];
                if stream.read_exact(&mut len_hdr).is_err() {
                    break;
                }
                let Ok(len) =
                    usize::from_str_radix(std::str::from_utf8(&len_hdr).unwrap_or("0"), 16)
                else {
                    break;
                };
                let mut cmd_bytes = vec![0_u8; len];
                if stream.read_exact(&mut cmd_bytes).is_err() {
                    break;
                }
                let cmd = String::from_utf8_lossy(&cmd_bytes);
                if cmd == "host:devices" {
                    let body = "emulator-5554\tdevice\n";
                    let _ = stream.write_all(format!("OKAY{:04x}{body}", body.len()).as_bytes());
                    break;
                } else if cmd.starts_with("host:transport:") {
                    let _ = stream.write_all(b"OKAY");
                } else if cmd.starts_with("shell:") {
                    let _ = stream.write_all(b"OKAY");
                    let ls_out = "total 8\ndrwxrwx--- 2 root sdcard_rw 4096 2026-12-14 12:00 Download\n-rw-rw---- 1 root sdcard_rw 128 2026-12-14 12:00 photo.jpg\n";
                    let _ = stream.write_all(ls_out.as_bytes());
                    break;
                } else if cmd == "sync:" {
                    let _ = stream.write_all(b"OKAY");
                    loop {
                        let mut op = [0_u8; 4];
                        let mut n_buf = [0_u8; 4];
                        if stream.read_exact(&mut op).is_err()
                            || stream.read_exact(&mut n_buf).is_err()
                        {
                            break;
                        }
                        let arg_len = u32::from_le_bytes(n_buf) as usize;
                        let mut arg = vec![0_u8; arg_len];
                        if arg_len > 0 && stream.read_exact(&mut arg).is_err() {
                            break;
                        }
                        let path_spec = String::from_utf8_lossy(&arg).into_owned();
                        match &op {
                            b"SEND" => {
                                let remote = path_spec
                                    .split_once(',')
                                    .map_or(path_spec.as_str(), |(p, _)| p)
                                    .to_owned();
                                let mut payload = Vec::new();
                                loop {
                                    let mut tag = [0_u8; 4];
                                    let mut sz_b = [0_u8; 4];
                                    if stream.read_exact(&mut tag).is_err()
                                        || stream.read_exact(&mut sz_b).is_err()
                                    {
                                        break;
                                    }
                                    let sz = u32::from_le_bytes(sz_b) as usize;
                                    if &tag == b"DATA" {
                                        let mut chunk = vec![0_u8; sz];
                                        if stream.read_exact(&mut chunk).is_err() {
                                            break;
                                        }
                                        payload.extend_from_slice(&chunk);
                                    } else {
                                        break;
                                    }
                                }
                                synced_srv.lock().expect("lock").insert(remote, payload);
                                let _ = stream.write_all(b"OKAY");
                                let _ = stream.write_all(&0_u32.to_le_bytes());
                            }
                            b"RECV" => {
                                let data = synced_srv
                                    .lock()
                                    .expect("lock")
                                    .get(&path_spec)
                                    .cloned()
                                    .unwrap_or_default();
                                let _ = stream.write_all(b"DATA");
                                let _ = stream.write_all(
                                    &u32::try_from(data.len()).unwrap_or(0).to_le_bytes(),
                                );
                                let _ = stream.write_all(&data);
                                let _ = stream.write_all(b"DONE");
                                let _ = stream.write_all(&0_u32.to_le_bytes());
                            }
                            _ => break,
                        }
                    }
                    break;
                } else {
                    let _ = stream.write_all(b"FAIL0004nope");
                    break;
                }
            }
        }
    });

    let base = std::env::temp_dir().join(format!("f9-adb-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("mkdir adb test");
    fs::write(base.join("upload.txt"), b"adb pure-rust sync transfer").expect("write upload.txt");

    let session = connect_url(&format!("adb://127.0.0.1:{port}/sdcard")).expect("connect mock adb");
    let entries = session.list_directory().expect("adb list");
    assert!(entries.iter().any(|e| e.name == "Download" && e.is_dir));
    assert!(
        entries
            .iter()
            .any(|e| e.name == "photo.jpg" && !e.is_dir && e.size == 128)
    );

    // Push & Pull over native ADB sync: protocol without requiring an external `adb` binary
    session
        .upload(&base, &["upload.txt".to_owned()], false, None)
        .expect("adb push");
    let dl = base.join("dl");
    session
        .download(&["upload.txt".to_owned()], &dl, false, None)
        .expect("adb pull");
    assert_eq!(
        fs::read(dl.join("upload.txt")).expect("read adb pull"),
        b"adb pure-rust sync transfer"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    let _ = fs::remove_dir_all(&base);

    // Also unit-test Android toybox ls -la parser directly
    let parsed = parse_adb_ls_la(
        "lrwxrwxrwx 1 root root 11 2026-12-14 10:00 sdcard -> /storage/self/primary\n",
    );
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "sdcard");
    assert!(parsed[0].is_symlink);
}

#[derive(Default)]
struct TestTransferObserver {
    cancelled: AtomicBool,
    bytes: std::sync::atomic::AtomicU64,
    completed: std::sync::atomic::AtomicU64,
}

impl f9_contracts::TransferObserver for TestTransferObserver {
    fn on_scan(&self, _current_item: &str) {}

    fn on_total_ready(&self, _total_bytes: u64, _total_files: usize) {}

    fn on_file_start(&self, _src: &str, _dst: &str, _total_bytes: u64) {}

    fn on_bytes_transferred(&self, delta_bytes: u64) {
        self.bytes.fetch_add(delta_bytes, Ordering::Relaxed);
    }

    fn on_file_complete(&self, total_bytes: u64) {
        self.completed.fetch_add(total_bytes, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// What a mock SSH server has been asked to do.
#[derive(Default)]
struct SshSeen {
    forwarded: AtomicUsize,
    writes: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct MockSshServer {
    root: std::path::PathBuf,
    authorized: Option<russh::keys::PublicKey>,
    seen: Arc<SshSeen>,
}

impl russh::server::Server for MockSshServer {
    type Handler = MockSshSession;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self::Handler {
        MockSshSession {
            root: self.root.clone(),
            authorized: self.authorized.clone(),
            seen: Arc::clone(&self.seen),
            channels: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }
}

struct MockSshSession {
    root: std::path::PathBuf,
    authorized: Option<russh::keys::PublicKey>,
    seen: Arc<SshSeen>,
    channels:
        Arc<tokio::sync::Mutex<HashMap<russh::ChannelId, russh::Channel<russh::server::Msg>>>>,
}

impl russh::server::Handler for MockSshSession {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(russh::server::Auth::Accept)
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: russh::server::PublicKeyOffer<'_>,
    ) -> Result<russh::server::Auth, Self::Error> {
        if user == "tester"
            && self
                .authorized
                .as_ref()
                .is_some_and(|key| key.key_data() == offer.public_key.key_data())
        {
            return Ok(russh::server::Auth::Accept);
        }
        Ok(russh::server::Auth::Reject {
            proceed_with_methods: Some(russh::MethodSet::from(&[russh::MethodKind::Password][..])),
            partial_success: false,
        })
    }

    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        if user == "tester" && password == "pw" {
            Ok(russh::server::Auth::Accept)
        } else {
            Ok(russh::server::Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<russh::server::Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let port = u16::try_from(port_to_connect).unwrap_or_default();
        let Ok(mut there) = tokio::net::TcpStream::connect((host_to_connect, port)).await else {
            return Ok(());
        };
        self.seen.forwarded.fetch_add(1, Ordering::SeqCst);
        reply.accept().await;
        tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut channel.into_stream(), &mut there).await;
        });
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: russh::ChannelId,
        name: &str,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            if let Some(channel) = self.channels.lock().await.remove(&channel_id) {
                session.channel_success(channel_id)?;
                let handler = MockSftpHandler {
                    root: self.root.clone(),
                    next_id: 1,
                    dir_done: HashMap::new(),
                    files: HashMap::new(),
                    seen: Arc::clone(&self.seen),
                };
                russh_sftp::server::run(channel.into_stream(), handler).await;
                return Ok(());
            }
        }
        session.channel_failure(channel_id)?;
        Ok(())
    }
}

struct MockSftpHandler {
    root: std::path::PathBuf,
    next_id: u64,
    dir_done: HashMap<Vec<u8>, (std::path::PathBuf, bool)>,
    files: HashMap<Vec<u8>, (std::path::PathBuf, Vec<u8>, bool)>,
    seen: Arc<SshSeen>,
}

impl MockSftpHandler {
    fn resolve(&self, remote: &str) -> std::path::PathBuf {
        let rel = remote.trim_start_matches('/');
        if rel.is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    fn alloc_handle(&mut self) -> Vec<u8> {
        let h = format!("h{}", self.next_id).into_bytes();
        self.next_id += 1;
        h
    }
}

impl russh_sftp::server::Handler for MockSftpHandler {
    type Error = russh_sftp::protocol::StatusCode;

    fn unimplemented(&self) -> Self::Error {
        russh_sftp::protocol::StatusCode::OpUnsupported
    }

    async fn realpath(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Name, Self::Error> {
        let resolved = if path == "." || path.is_empty() {
            "/".to_owned()
        } else {
            path
        };
        Ok(russh_sftp::protocol::Name {
            id,
            files: vec![russh_sftp::protocol::File::dummy(resolved)],
        })
    }

    async fn stat(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Attrs, Self::Error> {
        let p = self.resolve(&path);
        let meta = fs::metadata(&p).map_err(|_| russh_sftp::protocol::StatusCode::NoSuchFile)?;
        let perms = if meta.is_dir() { 0o040_755 } else { 0o100_644 };
        let attrs = russh_sftp::protocol::FileAttributes {
            size: Some(meta.len()),
            permissions: Some(perms),
            ..Default::default()
        };
        Ok(russh_sftp::protocol::Attrs { id, attrs })
    }

    async fn opendir(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
        let p = self.resolve(&path);
        let h = self.alloc_handle();
        let handle = russh_sftp::protocol::SftpHandle::from(h.as_slice());
        self.dir_done.insert(h, (p, false));
        Ok(russh_sftp::protocol::Handle { id, handle })
    }

    async fn readdir(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<russh_sftp::protocol::Name, Self::Error> {
        let Some((dir, done)) = self.dir_done.get_mut(handle.as_bytes()) else {
            return Err(russh_sftp::protocol::StatusCode::Failure);
        };
        if *done {
            return Err(russh_sftp::protocol::StatusCode::Eof);
        }
        *done = true;
        let mut files = Vec::new();
        if let Ok(rd) = fs::read_dir(dir.as_path()) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                let meta = ent.metadata().ok();
                let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
                let attrs = russh_sftp::protocol::FileAttributes {
                    size: Some(meta.map_or(0, |m| m.len())),
                    permissions: Some(if is_dir { 0o040_755 } else { 0o100_644 }),
                    ..Default::default()
                };
                files.push(russh_sftp::protocol::File::new(name, attrs));
            }
        }
        Ok(russh_sftp::protocol::Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: russh_sftp::protocol::OpenFlags,
        _attrs: russh_sftp::protocol::FileAttributes,
    ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
        let p = self.resolve(&filename);
        let is_write = pflags.contains(russh_sftp::protocol::OpenFlags::WRITE)
            || pflags.contains(russh_sftp::protocol::OpenFlags::CREATE);
        let data = if is_write {
            self.seen.writes.lock().expect("writes").push(filename);
            Vec::new()
        } else {
            fs::read(&p).map_err(|_| russh_sftp::protocol::StatusCode::NoSuchFile)?
        };
        let h = self.alloc_handle();
        let handle = russh_sftp::protocol::SftpHandle::from(h.as_slice());
        self.files.insert(h, (p, data, is_write));
        Ok(russh_sftp::protocol::Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<russh_sftp::protocol::Data, Self::Error> {
        let Some((_, data, _)) = self.files.get(handle.as_bytes()) else {
            return Err(russh_sftp::protocol::StatusCode::Failure);
        };
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= data.len() {
            return Err(russh_sftp::protocol::StatusCode::Eof);
        }
        let end = start.saturating_add(len as usize).min(data.len());
        Ok(russh_sftp::protocol::Data {
            id,
            data: data[start..end].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
        offset: u64,
        chunk: Vec<u8>,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        let Some((_, buf, _)) = self.files.get_mut(handle.as_bytes()) else {
            return Err(russh_sftp::protocol::StatusCode::Failure);
        };
        let start = usize::try_from(offset).unwrap_or(0);
        let needed = start.saturating_add(chunk.len());
        if buf.len() < needed {
            buf.resize(needed, 0);
        }
        buf[start..needed].copy_from_slice(&chunk);
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".to_owned(),
            language_tag: "en-US".to_owned(),
        })
    }

    async fn close(
        &mut self,
        id: u32,
        handle: russh_sftp::protocol::SftpHandle,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        let _ = self.dir_done.remove(handle.as_bytes());
        if let Some((path, data, is_write)) = self.files.remove(handle.as_bytes()) {
            if is_write {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(path, data);
            }
        }
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".to_owned(),
            language_tag: "en-US".to_owned(),
        })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: russh_sftp::protocol::FileAttributes,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        fs::create_dir(self.resolve(&path))
            .map_err(|_| russh_sftp::protocol::StatusCode::Failure)?;
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".to_owned(),
            language_tag: "en-US".to_owned(),
        })
    }

    async fn remove(
        &mut self,
        id: u32,
        filename: String,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        let p = self.resolve(&filename);
        fs::remove_file(p).map_err(|_| russh_sftp::protocol::StatusCode::NoSuchFile)?;
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".to_owned(),
            language_tag: "en-US".to_owned(),
        })
    }
}

#[test]
fn mock_sftp_server_supports_auth_list_upload_download_delete_and_cancel() {
    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};

    let base = std::env::temp_dir().join(format!("f9-sftp-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let srv_root = base.join("srv");
    let local_dir = base.join("local");
    fs::create_dir_all(&srv_root).expect("mkdir srv");
    fs::create_dir_all(&local_dir).expect("mkdir local");
    fs::write(
        local_dir.join("payload.bin"),
        b"pure-rust russh sftp transfer",
    )
    .expect("write");

    let key = PrivateKey::new(
        KeypairData::Ed25519(Ed25519Keypair::from_seed(&[42_u8; 32])),
        "f9-test",
    )
    .expect("ed25519 key");
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        auth_rejection_time: std::time::Duration::from_millis(10),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        ..Default::default()
    });

    let port = spawn_mock_sftp(config, srv_root.clone(), None);
    let session =
        connect_url(&format!("sftp://tester:pw@127.0.0.1:{port}/")).expect("connect sftp");

    let obs = TestTransferObserver::default();
    session
        .upload(&local_dir, &["payload.bin".to_owned()], false, Some(&obs))
        .expect("sftp upload");
    assert_eq!(obs.bytes.load(Ordering::Relaxed), 29);

    let entries = session.list_directory().expect("sftp list");
    assert!(
        entries
            .iter()
            .any(|e| e.name == "payload.bin" && e.size == 29)
    );

    let dl = base.join("dl");
    session
        .download(&["payload.bin".to_owned()], &dl, false, Some(&obs))
        .expect("sftp download");
    assert_eq!(
        fs::read(dl.join("payload.bin")).expect("read sftp dl"),
        b"pure-rust russh sftp transfer"
    );

    // Verify cancellable progress observer aborts cleanly with PanelError::Cancelled
    let cancel_obs = TestTransferObserver {
        cancelled: AtomicBool::new(true),
        ..Default::default()
    };
    let cancelled_res = session.download(
        &["payload.bin".to_owned()],
        &base.join("cancelled"),
        false,
        Some(&cancel_obs),
    );
    assert!(matches!(
        cancelled_res,
        Err(f9_contracts::PanelError::Cancelled)
    ));

    session
        .delete(&["payload.bin".to_owned()], None)
        .expect("sftp delete");
    let after = session.list_directory().expect("sftp list after delete");
    assert!(!after.iter().any(|e| e.name == "payload.bin"));
    assert!(!session.console_log().is_empty());

    connect_by_ssh_config_alias(&base, &srv_root);

    let _ = fs::remove_dir_all(&base);
}

fn spawn_mock_sftp(
    config: Arc<russh::server::Config>,
    root: std::path::PathBuf,
    authorized: Option<russh::keys::PublicKey>,
) -> u16 {
    spawn_watched_sftp(config, root, authorized, Arc::default())
}

fn spawn_watched_sftp(
    config: Arc<russh::server::Config>,
    root: std::path::PathBuf,
    authorized: Option<russh::keys::PublicKey>,
    seen: Arc<SshSeen>,
) -> u16 {
    use russh::server::Server as _;

    let (port_tx, port_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind sftp");
            let port = listener.local_addr().expect("addr").port();
            let _ = port_tx.send(port);
            let mut server = MockSshServer {
                root,
                authorized,
                seen,
            };
            let _ = server.run_on_socket(config, &listener).await;
        });
    });
    port_rx.recv().expect("receive port")
}

/// An RSA-only server reached through a `Host` alias, as older SSH servers are.
fn connect_by_ssh_config_alias(base: &std::path::Path, srv_root: &std::path::Path) {
    use russh::keys::{Algorithm, load_secret_key};

    let rsa_key = |name: &str| {
        let path = base.join(name);
        let made = std::process::Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "rsa", "-b", "2048", "-N", "", "-f"])
            .arg(&path)
            .output()
            .expect("ssh-keygen");
        assert!(made.status.success());
        load_secret_key(&path, None).expect("load rsa key")
    };
    let host_key = rsa_key("host_rsa");
    let user_key = rsa_key("user_rsa");
    let server = Arc::new(russh::server::Config {
        keys: vec![host_key],
        preferred: russh::Preferred {
            key: std::borrow::Cow::Borrowed(&[Algorithm::Rsa { hash: None }]),
            ..russh::Preferred::DEFAULT
        },
        auth_rejection_time: std::time::Duration::from_millis(10),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        ..Default::default()
    });
    let port = spawn_mock_sftp(
        server,
        srv_root.to_path_buf(),
        Some(user_key.public_key().clone()),
    );

    let dir = base.display();
    let host = |alias: &str, extra: &str| {
        format!(
            "Host {alias}\n HostName 127.0.0.1\n Port {port}\n User tester\n \
             HostKeyAlias box-key\n UserKnownHostsFile {dir}/known_hosts\n \
             GlobalKnownHostsFile /dev/null\n IdentityFile {dir}/user_rsa\n \
             IdentitiesOnly yes\n IdentityAgent none\n{extra}"
        )
    };
    let config_file = base.join("ssh_config");
    fs::write(
        &config_file,
        [
            host("box", " HostKeyAlgorithms +ssh-rsa\n"),
            host("modern", ""),
        ]
        .concat(),
    )
    .expect("write ssh_config");
    let connect = |url: &str| {
        SftpBackend::connect_with_config(
            &NetFsTarget::parse_url(url).expect("parse alias url"),
            Arc::new(NetFsConsoleLog::new()),
            Some(&config_file),
        )
    };

    let Ok(SftpConnectOutcome::UnknownHostKey(challenge)) = connect("sftp://box") else {
        panic!("an unrecorded host key must be confirmed");
    };
    assert_eq!(challenge.host_pattern, "box-key");
    assert_eq!(challenge.algorithm, "ssh-rsa");
    record_known_host(&challenge).expect("record into the configured file");
    assert!(base.join("known_hosts").is_file());
    let Ok(SftpConnectOutcome::Connected(backend)) = connect("sftp://box") else {
        panic!("alias must connect with its configured port, user and key");
    };
    assert_eq!(
        backend.server_key(),
        Some(format!("sftp://tester@127.0.0.1:{port}"))
    );
    assert_eq!(backend.display_host(), "box");

    let denied = connect("sftp://nobody@box").expect_err("an explicit user wins");
    assert!(denied.to_string().contains("nobody@127.0.0.1"), "{denied}");
    assert!(connect("sftp://modern").is_err(), "ssh-rsa needs opting in");
}

/// Forwards connections to a server, and can cut or freeze them as a network does.
struct Proxy {
    port: u16,
    state: Arc<ProxyState>,
}

#[derive(Default)]
struct ProxyState {
    connections: Mutex<Vec<TcpStream>>,
    frozen: AtomicBool,
    /// Bytes the client may still send before the connections are cut.
    budget: Mutex<Option<usize>>,
}

impl ProxyState {
    fn cut(&self) {
        for stream in self.connections.lock().expect("connections").drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn pump(&self, mut from: TcpStream, mut to: TcpStream, upward: bool) {
        let mut buf = [0_u8; 16 * 1024];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            while self.frozen.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
            let spent = upward && {
                let mut budget = self.budget.lock().expect("budget");
                let spent = budget.is_some_and(|left| left < n);
                *budget = budget.filter(|_| !spent).map(|left| left - n);
                spent
            };
            if spent {
                self.cut();
                return;
            }
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    }
}

impl Proxy {
    fn to(server: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind proxy");
        let port = listener.local_addr().expect("addr").port();
        let state = Arc::new(ProxyState::default());
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(upstream) = TcpStream::connect(("127.0.0.1", server)) else {
                    continue;
                };
                for stream in [&client, &upstream] {
                    let clone = stream.try_clone().expect("clone");
                    shared.connections.lock().expect("connections").push(clone);
                }
                for (from, to, upward) in [(&client, &upstream, true), (&upstream, &client, false)]
                {
                    let (from, to) = (
                        from.try_clone().expect("clone"),
                        to.try_clone().expect("clone"),
                    );
                    let state = Arc::clone(&shared);
                    thread::spawn(move || state.pump(from, to, upward));
                }
            }
        });
        Self { port, state }
    }
}

fn short_timeouts() -> Timeouts {
    Timeouts {
        connect: Duration::from_millis(900),
        request: Duration::from_millis(900),
        stall: Duration::from_secs(1),
        keepalive: Duration::from_secs(30),
    }
}

fn ed25519(seed: u8) -> russh::keys::PrivateKey {
    use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};

    russh::keys::PrivateKey::new(
        KeypairData::Ed25519(Ed25519Keypair::from_seed(&[seed; 32])),
        "f9-test",
    )
    .expect("ed25519 key")
}

fn server_config(seed: u8) -> Arc<russh::server::Config> {
    Arc::new(russh::server::Config {
        keys: vec![ed25519(seed)],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    })
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("f9-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("srv")).expect("mkdir srv");
    fs::create_dir_all(dir.join("local")).expect("mkdir local");
    dir
}

#[test]
fn a_server_that_never_answers_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent server");
    let port = listener.local_addr().expect("addr").port();
    let silent = thread::spawn(move || {
        // Held open, or a closed connection would answer for the server.
        let held: Vec<_> = listener.incoming().take(4).collect();
        thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    for url in [
        format!("sftp://tester@127.0.0.1:{port}/"),
        format!("ftp://tester@127.0.0.1:{port}/"),
        format!("webdav://127.0.0.1:{port}/"),
        format!("adb://127.0.0.1:{port}/"),
    ] {
        let mut target = NetFsTarget::parse_url(&url).expect("parse url");
        target.timeouts = short_timeouts();
        let started = Instant::now();
        // WebDAV has no connection of its own, so its first request is the listing.
        let error = connect_target(&target)
            .and_then(|session| session.list_directory())
            .expect_err("a silent server is given up on");
        assert!(error.to_string().contains("timed out"), "{url}: {error}");
        assert!(started.elapsed() < Duration::from_secs(4), "{url}");
    }
    drop(silent);
}

#[test]
fn a_dropped_sftp_connection_is_reopened_and_an_upload_is_not_repeated() {
    let base = scratch("sftp-drop");
    let (srv, local) = (base.join("srv"), base.join("local"));
    fs::write(local.join("big.bin"), vec![7_u8; 2 << 20]).expect("write big");
    fs::write(srv.join("kept.txt"), b"kept").expect("write kept");
    let seen = Arc::new(SshSeen::default());
    let port = spawn_watched_sftp(server_config(1), srv.clone(), None, Arc::clone(&seen));
    let proxy = Proxy::to(port);
    let mut target = NetFsTarget::parse_url(&format!("sftp://tester:pw@127.0.0.1:{}/", proxy.port))
        .expect("parse url");
    target.timeouts = short_timeouts();
    let session = connect_target(&target).expect("connect");
    let listed = || {
        session
            .list_directory()
            .expect("list")
            .iter()
            .any(|e| e.name == "kept.txt")
    };
    assert!(listed());

    proxy.state.cut();
    assert!(listed(), "a listing survives a dropped connection");
    assert!(session.console_log().iter().any(|l| l == "Reconnecting"));

    proxy.state.cut();
    session
        .make_directory("after")
        .expect("a change reopens first");
    assert!(srv.join("after").is_dir());

    *proxy.state.budget.lock().expect("budget") = Some(200 * 1024);
    let error = session
        .upload(&local, &["big.bin".to_owned()], false, None)
        .expect_err("the upload was interrupted");
    assert!(error.to_string().contains("not repeated"), "{error}");
    let writes = seen.writes.lock().expect("writes").clone();
    assert_eq!(writes.iter().filter(|w| w.ends_with("big.bin")).count(), 1);
    assert!(listed());

    proxy.state.frozen.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let error = session
        .download(&["kept.txt".to_owned()], &local, false, None)
        .expect_err("nothing arrives");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(6));
    proxy.state.frozen.store(false, Ordering::SeqCst);
    session
        .download(&["kept.txt".to_owned()], &local, false, None)
        .expect("the server answers again");
    assert_eq!(fs::read(local.join("kept.txt")).expect("read"), b"kept");
    let _ = fs::remove_dir_all(&base);
}

/// An FTP server with one file, `slow.bin`, whose download stops half way.
fn spawn_ftp() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ftp");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        for control in listener.incoming().flatten() {
            thread::spawn(move || serve_ftp(control));
        }
    });
    port
}

fn serve_ftp(mut control: TcpStream) {
    let mut lines = BufReader::new(control.try_clone().expect("clone")).lines();
    let mut data: Option<TcpListener> = None;
    let _ = control.write_all(b"220 ready\r\n");
    while let Some(Ok(line)) = lines.next() {
        let reply: String = match line.split(' ').next().unwrap_or("") {
            "USER" => "331 password\r\n".into(),
            "PASS" => "230 in\r\n".into(),
            "PWD" => "257 \"/\"\r\n".into(),
            "PASV" | "EPSV" => {
                let listener = TcpListener::bind("127.0.0.1:0").expect("bind data");
                let port = listener.local_addr().expect("addr").port();
                data = Some(listener);
                format!("227 passive (127,0,0,1,{},{})\r\n", port >> 8, port & 0xFF)
            }
            "SIZE" => "213 100\r\n".into(),
            verb @ ("LIST" | "RETR") => {
                let _ = control.write_all(b"150 open\r\n");
                let Some(Ok((mut stream, _))) = data.take().map(|l| l.accept()) else {
                    break;
                };
                if verb == "LIST" {
                    let _ = stream.write_all(b"-rw-r--r-- 1 u g 100 Dec 14 12:00 slow.bin\r\n");
                    drop(stream);
                } else {
                    let _ = stream.write_all(&[1; 50]);
                    // The rest never comes.
                    thread::sleep(Duration::from_secs(4));
                }
                "226 done\r\n".into()
            }
            _ => "200 ok\r\n".into(),
        };
        if control.write_all(reply.as_bytes()).is_err() {
            break;
        }
    }
}

#[test]
fn a_dropped_or_stalled_ftp_connection_is_noticed() {
    let proxy = Proxy::to(spawn_ftp());
    let mut target = NetFsTarget::parse_url(&format!("ftp://tester:pw@127.0.0.1:{}/", proxy.port))
        .expect("parse url");
    target.timeouts = short_timeouts();
    let session = connect_target(&target).expect("connect");
    let listed = || {
        session
            .list_directory()
            .expect("list")
            .iter()
            .any(|e| e.name == "slow.bin")
    };
    assert!(listed());
    proxy.state.cut();
    assert!(listed(), "a listing survives a dropped connection");

    let base = scratch("ftp-stall");
    let error = session
        .download(&["slow.bin".to_owned()], &base.join("local"), false, None)
        .expect_err("the download stalls");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(listed(), "the next request has a fresh connection");
    let _ = fs::remove_dir_all(&base);
}

/// Writes `key` to `path` as `ssh-keygen` would, encrypted with `passphrase` unless empty.
fn write_key(path: &std::path::Path, passphrase: &str) -> russh::keys::PublicKey {
    let made = std::process::Command::new("/usr/bin/ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
        .arg(path)
        .output()
        .expect("ssh-keygen");
    assert!(made.status.success());
    // The public key has to come from the private file itself.
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    let key = russh::keys::load_public_key(&public).expect("public key");
    fs::remove_file(public).expect("remove .pub");
    key
}

#[test]
fn encrypted_keys_and_jump_hosts_connect() {
    use_mock_keychain();
    let base = scratch("ssh-jump");
    let jump_key = write_key(&base.join("jump_key"), "");
    let locked_key = write_key(&base.join("locked_key"), "open sesame");
    write_key(&base.join("strange_key"), "unused");
    let jump_seen = Arc::new(SshSeen::default());
    let jump = spawn_watched_sftp(
        server_config(2),
        base.join("srv"),
        Some(jump_key),
        Arc::clone(&jump_seen),
    );
    let inner = spawn_mock_sftp(server_config(3), base.join("srv"), Some(locked_key));

    let dir = base.display();
    let host = |alias: &str, port: u16, key: &str, extra: &str| {
        format!(
            "Host {alias}\n HostName 127.0.0.1\n Port {port}\n User tester\n \
             HostKeyAlias {alias}-key\n UserKnownHostsFile {dir}/known_hosts\n \
             GlobalKnownHostsFile /dev/null\n IdentityFile {dir}/{key}\n IdentityAgent none\n \
             IdentitiesOnly yes\n{extra}"
        )
    };
    let config_file = base.join("ssh_config");
    fs::write(
        &config_file,
        [
            host("jump", jump, "jump_key", ""),
            host("inner", inner, "locked_key", " ProxyJump jump\n"),
            host(
                "piped",
                inner,
                "locked_key",
                " ProxyCommand /usr/bin/nc %h %p\n",
            ),
            host("stranger", inner, "strange_key", ""),
        ]
        .concat(),
    )
    .expect("write ssh_config");
    let connect = |alias: &str, answer: Option<(&str, bool)>| {
        let mut target =
            NetFsTarget::parse_url(&format!("sftp://{alias}")).expect("parse alias url");
        target.passphrases = answer
            .map(|(passphrase, save)| KeyPassphrase {
                key: base.join("locked_key"),
                passphrase: passphrase.to_owned(),
                save,
            })
            .into_iter()
            .collect();
        SftpBackend::connect_with_config(
            &target,
            Arc::new(NetFsConsoleLog::new()),
            Some(&config_file),
        )
    };
    let trust = |alias: &str| {
        let Ok(SftpConnectOutcome::UnknownHostKey(challenge)) = connect(alias, None) else {
            panic!("the host key of {alias} must be confirmed");
        };
        record_known_host(&challenge).expect("record host key");
        challenge.host_pattern
    };
    let asked = |answer| {
        let Ok(SftpConnectOutcome::Passphrase(request)) = connect("inner", answer) else {
            panic!("a passphrase must be asked for");
        };
        assert_eq!(request.key, base.join("locked_key"));
        request.wrong
    };
    let connected = |outcome| match outcome {
        Ok(SftpConnectOutcome::Connected(backend)) => backend,
        other => panic!("expected a connection, got {other:?}"),
    };

    // Each host on the way is checked, the jump host first.
    assert_eq!(trust("inner"), "jump-key");
    assert_eq!(trust("inner"), "inner-key");
    assert!(!asked(None));
    assert!(asked(Some(("wrong", false))));
    let skipped = connect("inner", Some(("", false))).expect_err("no other way in");
    assert!(skipped.to_string().contains("rejected"), "{skipped}");

    let backend = connected(connect("inner", Some(("open sesame", true))));
    assert!(backend.list("/").is_ok());
    assert!(jump_seen.forwarded.load(Ordering::SeqCst) > 0);
    // The saved passphrase opens the key from then on.
    connected(connect("inner", None));
    trust("piped");
    connected(connect("piped", None));

    trust("stranger");
    let refused = connect("stranger", None).expect_err("the server does not want the key");
    assert!(refused.to_string().contains("rejected"), "{refused}");
    let _ = fs::remove_dir_all(&base);
}
