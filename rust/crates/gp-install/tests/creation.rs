//! The creation flows against fakes: SteamCMD, the network, the signature check and the MSI unpacker. Real HTTP only
//! to a stub server on 127.0.0.1 (gp-net's loopback test mode), and real archives and folders.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gp_games::PackInstallStep;
use gp_install::creation::{
    slugify, BoxFut, Consent, CreateErrorKind, CreateRequest, CreationConfig, CreationManager,
    Deps, DownloadRequest, Downloaded, Downloader, InstallSource, JobSnapshot, Log, NetDownloader,
    PortDef, ServerSpec, SteamRunner, ZipSpec, MARKER_FILE,
};
use gp_install::install_steps::{run_install_steps, StepContext, StepError};
use gp_install::plan::{self, Implicit, WebExtra, WebKind, WebResolver, WebSpec};
use gp_install::prereq::{
    install_extra, MsiUnpacker, PrereqEnv, PrereqOutcome, Signature, SignatureCheck,
};
use gp_install::servers_store::ServerStore;
use gp_install::steamcmd::{AppJob, CancelToken, JobReport, RunOutput, SteamError};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

// ---- fakes ------------------------------------------------------------------------------------------------------

#[derive(Clone)]
enum SteamMode {
    /// Writes a file into the folder and confirms the install.
    Succeed,
    /// SteamCMD gives up with this message.
    Fail(&'static str),
    /// SteamCMD runs until the job is cancelled, then reports that it was stopped.
    WaitForCancel,
}

struct FakeSteam {
    mode: SteamMode,
    calls: Mutex<Vec<AppJob>>,
}

impl SteamRunner for FakeSteam {
    fn app_job(
        &self,
        job: AppJob,
        cancel: CancelToken,
        log: Log,
    ) -> BoxFut<'_, Result<JobReport, SteamError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(job.clone());
            log("fake SteamCMD: starting");
            match &self.mode {
                SteamMode::Succeed => {
                    if let Some(dir) = &job.install_dir {
                        fs::create_dir_all(dir).unwrap();
                        fs::write(dir.join("server.bin"), b"game").unwrap();
                    }
                    Ok(JobReport {
                        attempts: 1,
                        exit_code: Some(0),
                    })
                }
                SteamMode::Fail(message) => Err(SteamError::Failed {
                    message: (*message).to_string(),
                }),
                SteamMode::WaitForCancel => {
                    cancel.cancelled().await;
                    Err(SteamError::Cancelled)
                }
            }
        })
    }

    fn raw_run(
        &self,
        _exe: PathBuf,
        _args: Vec<String>,
        _timeout: Duration,
        _cancel: CancelToken,
    ) -> BoxFut<'_, Result<RunOutput, SteamError>> {
        Box::pin(async {
            Ok(RunOutput {
                exit_code: Some(0),
                transcript: String::new(),
            })
        })
    }
}

/// Answers JSON lookups and downloads from tables. A download is checked against the pinned SHA-256 as gp-net does.
#[derive(Default)]
struct FakeNet {
    json: Mutex<HashMap<String, Value>>,
    files: Mutex<HashMap<String, Vec<u8>>>,
    head: Option<u64>,
    loopback: bool,
}

impl Downloader for FakeNet {
    fn get_json(&self, url: String, _hosts: Vec<String>) -> BoxFut<'_, Result<Value, String>> {
        Box::pin(async move {
            let found = self.json.lock().unwrap().get(&url).cloned();
            found.ok_or_else(|| format!("no fake answer for {url}"))
        })
    }

    fn head_length(&self, _url: String, _hosts: Vec<String>) -> BoxFut<'_, Result<u64, String>> {
        Box::pin(async move { self.head.ok_or_else(|| "no fake size".to_string()) })
    }

    fn download(&self, req: DownloadRequest) -> BoxFut<'_, Result<Downloaded, String>> {
        Box::pin(async move {
            let bytes = self.files.lock().unwrap().get(&req.url).cloned();
            let bytes = bytes.ok_or_else(|| format!("no fake file for {}", req.url))?;
            if bytes.len() as u64 > req.max_bytes {
                return Err("The download is larger than it should be, so it was stopped.".into());
            }
            let digest = sha256_hex(&bytes);
            if let Some(want) = &req.sha256 {
                if &digest != want {
                    return Err(
                        "The download doesn't match the checksum, so it was deleted.".into(),
                    );
                }
            }
            fs::write(&req.dest, &bytes).unwrap();
            Ok(Downloaded {
                bytes: bytes.len() as u64,
                sha256: digest,
            })
        })
    }

    fn allows_http_loopback(&self) -> bool {
        self.loopback
    }
}

struct FakeSig {
    status: &'static str,
    subject: &'static str,
}

impl SignatureCheck for FakeSig {
    fn check(&self, _file: &Path) -> Result<Signature, String> {
        Ok(Signature {
            status: self.status.into(),
            subject: self.subject.into(),
        })
    }
}

/// Writes the given files into the folder it is asked to unpack into.
struct FakeMsi {
    files: Vec<(&'static str, &'static [u8])>,
}

impl MsiUnpacker for FakeMsi {
    fn unpack(&self, _msi: &Path, dir: &Path) -> Result<(), String> {
        for (name, bytes) in &self.files {
            fs::write(dir.join(name), bytes).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

// ---- harness ----------------------------------------------------------------------------------------------------

struct Harness {
    _dir: tempfile::TempDir,
    root: PathBuf,
    servers: PathBuf,
    steamcmd: PathBuf,
    store: Arc<ServerStore>,
    steam: Arc<FakeSteam>,
    manager: CreationManager,
}

impl Harness {
    fn store_file(&self) -> PathBuf {
        self.root.join("data").join("servers.json")
    }
}

async fn harness(mode: SteamMode, downloader: Arc<dyn Downloader>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let servers = root.join("servers");
    fs::create_dir_all(&servers).unwrap();
    let steamcmd = root.join("tools").join("steamcmd.exe");
    fs::create_dir_all(steamcmd.parent().unwrap()).unwrap();
    fs::write(&steamcmd, b"fake steamcmd").unwrap();
    fs::create_dir_all(root.join("data")).unwrap();
    let store = Arc::new(
        ServerStore::open(root.join("data").join("servers.json"))
            .await
            .unwrap(),
    );
    let steam = Arc::new(FakeSteam {
        mode,
        calls: Mutex::new(Vec::new()),
    });
    let manager = CreationManager::new(
        CreationConfig {
            servers_root: servers.clone(),
            jobs_dir: root.join("jobs"),
            steamcmd_managed: steamcmd.clone(),
            steamcmd_recorded: None,
            panel_port: 8000,
            reserved_ports: vec![9999],
            port_owners: None,
            refresh: None,
        },
        Deps {
            extras: Arc::new(gp_install::creation::NoExtras),
            store: store.clone(),
            steam: steam.clone(),
            downloader,
            signature: Arc::new(FakeSig {
                status: "Valid",
                subject: "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond",
            }),
            msi: Arc::new(FakeMsi { files: Vec::new() }),
            windows: true,
        },
    );
    Harness {
        _dir: dir,
        root,
        servers,
        steamcmd,
        store,
        steam,
        manager,
    }
}

fn plain_harness(mode: SteamMode) -> impl std::future::Future<Output = Harness> {
    harness(mode, Arc::new(FakeNet::default()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// A stub server on 127.0.0.1 that serves `body` at `/server.zip`.
async fn serve_body(body: Vec<u8>) -> SocketAddr {
    let body = Arc::new(body);
    let app = axum::Router::new().route(
        "/server.zip",
        axum::routing::get(move || {
            let body = body.clone();
            async move { body.as_ref().clone() }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

fn steam_spec(app_id: u32) -> ServerSpec {
    let mut entry = Map::new();
    entry.insert("type".into(), json!("valheim"));
    entry.insert("method".into(), json!("process"));
    entry.insert("host".into(), json!("127.0.0.1"));
    entry.insert("autoUpdate".into(), json!(false));
    entry.insert("updateAppId".into(), json!(app_id));
    ServerSpec {
        game_id: "valheim".into(),
        display_name: "Valheim".into(),
        shared: false,
        sibling_dir: None,
        ports: vec![
            PortDef {
                key: "port".into(),
                label: "Game port".into(),
            },
            PortDef {
                key: "queryPort".into(),
                label: "Query port".into(),
            },
        ],
        implicit_ports: Vec::new(),
        requires_eula: false,
        install: InstallSource::Steam {
            app_id,
            branch: None,
            mod_name: None,
            linux_takes_windows: false,
        },
        pack: None,
        entry,
    }
}

fn ports(port: u16, query: u16) -> Map<String, Value> {
    match json!({ "port": port, "queryPort": query }) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn request(name: &str, params: Map<String, Value>, consent: Consent) -> CreateRequest {
    CreateRequest {
        name: name.into(),
        slug: None,
        install_parent: None,
        params,
        consent,
        eula_accepted: false,
    }
}

fn steam_consent() -> Consent {
    Consent {
        steamcmd: true,
        ..Consent::default()
    }
}

/// Waits until the job leaves its running states.
async fn wait_done(manager: &CreationManager, job_id: &str) -> JobSnapshot {
    for _ in 0..1000 {
        let snap = manager.job(job_id).expect("the job is known");
        if !matches!(
            snap.status.as_str(),
            "queued" | "installing" | "downloading" | "configuring"
        ) {
            return snap;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the job did not finish");
}

async fn wait_for_status(manager: &CreationManager, job_id: &str, status: &str) {
    for _ in 0..1000 {
        if manager.job(job_id).is_some_and(|s| s.status == status) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the job never reached {status}");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

// ---- steam --------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn steam_success_registers_the_server_after_the_verdict() {
    let h = plain_harness(SteamMode::Succeed).await;
    let id = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;

    assert_eq!(snap.status, "done", "{:?}", snap.error);
    assert_eq!(snap.server_name.as_deref(), Some("Alpha"));
    assert!(h.servers.join("alpha").join("server.bin").exists());
    assert!(h.servers.join("alpha").join(MARKER_FILE).exists());

    let calls = h.steam.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].app_id, 896660);
    assert!(calls[0].validate);

    let doc = read_json(&h.store_file());
    assert_eq!(doc["schemaVersion"], 1);
    let servers = doc["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    let entry = &servers[0];
    assert_eq!(entry["name"], "Alpha");
    assert_eq!(entry["port"], 2456);
    assert_eq!(entry["queryPort"], 2458);
    assert_eq!(entry["updateAppId"], 896660);
    assert_eq!(entry["source"], "created");
    assert!(entry["id"].is_string());
    assert!(entry["createdAt"].is_string());

    let text = fs::read_to_string(h.store_file()).unwrap();
    assert!(
        text.starts_with("{\n\t\"schemaVersion\": 1,\n\t\"servers\": ["),
        "{text}"
    );
    assert!(text.ends_with("}\n"));
}

#[tokio::test]
async fn steam_failure_removes_the_folder_it_made() {
    let h = plain_harness(SteamMode::Fail(
        "SteamCMD couldn't install the game: Disk Write Failure",
    ))
    .await;
    let id = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;

    assert_eq!(snap.status, "error");
    assert!(snap.error.unwrap().contains("Disk Write Failure"));
    assert!(
        !h.servers.join("alpha").exists(),
        "the partial folder must be removed"
    );
    assert!(
        h.store.all().await.is_empty(),
        "a failed install is not registered"
    );
    assert!(
        !h.store_file().exists()
            || read_json(&h.store_file())["servers"]
                .as_array()
                .unwrap()
                .is_empty()
    );
}

#[tokio::test]
async fn steam_failure_keeps_an_empty_folder_that_was_already_there() {
    let h = plain_harness(SteamMode::Fail("SteamCMD couldn't install the game: nope")).await;
    fs::create_dir_all(h.servers.join("alpha")).unwrap();
    let id = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;

    assert_eq!(snap.status, "error");
    assert!(
        h.servers.join("alpha").is_dir(),
        "a folder that was there before is never removed"
    );
}

#[tokio::test]
async fn a_non_empty_folder_of_the_same_name_is_refused_up_front() {
    let h = plain_harness(SteamMode::Succeed).await;
    fs::create_dir_all(h.servers.join("alpha")).unwrap();
    fs::write(h.servers.join("alpha").join("mine.txt"), b"keep").unwrap();
    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(h.servers.join("alpha").join("mine.txt").exists());
}

#[tokio::test]
async fn cancel_stops_the_install_and_removes_the_folder() {
    let h = plain_harness(SteamMode::WaitForCancel).await;
    let id = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    wait_for_status(&h.manager, &id, "installing").await;

    assert!(h.manager.cancel(&id));
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "cancelled");
    assert!(!h.servers.join("alpha").exists());
    assert!(h.store.all().await.is_empty());
    assert!(!h.manager.cancel(&id), "a finished job can't be cancelled");
    assert!(!h.manager.cancel("nope-1"));
    assert!(h.manager.job("../escape-1").is_none());
}

#[tokio::test]
async fn steamcmd_missing_needs_consent_first() {
    let h = plain_harness(SteamMode::Succeed).await;
    fs::remove_file(&h.steamcmd).unwrap();
    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2458), Consent::default()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::NotAccepted);
    assert_eq!(err.code, Some("steamcmd-not-installed"));
    assert!(
        !h.servers.join("alpha").exists(),
        "nothing is made before the consent"
    );
}

// ---- validation ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn port_used_by_another_server_is_refused() {
    let h = plain_harness(SteamMode::Succeed).await;
    h.store
        .add(json!({ "name": "Beta", "port": 2456, "queryPort": 2458 }))
        .await
        .unwrap();

    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(2456, 2460), steam_consent()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(err.message.contains("Beta"), "{}", err.message);

    // The port just after Beta's game port is kept free by Beta, so it is taken too.
    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Gamma", ports(2457, 2470), steam_consent()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(err.message.contains("Beta"), "{}", err.message);
    assert!(
        h.servers.read_dir().unwrap().next().is_none(),
        "a refused create makes nothing"
    );
}

#[tokio::test]
async fn panel_and_reserved_ports_are_refused() {
    let h = plain_harness(SteamMode::Succeed).await;
    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(8000, 8002), steam_consent()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Invalid);
    assert!(
        err.message.contains("GodlyPanel itself uses"),
        "{}",
        err.message
    );

    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(9999, 10001), steam_consent()),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("reserved list"), "{}", err.message);

    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Alpha", ports(500, 10001), steam_consent()),
        )
        .await
        .unwrap_err();
    assert!(
        err.message.contains("whole number from 1024 to 65535"),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn implied_port_clash_is_refused() {
    let h = plain_harness(SteamMode::Succeed).await;
    h.store
        .add(json!({ "name": "Beta", "port": 3003 }))
        .await
        .unwrap();
    let mut spec = steam_spec(896660);
    spec.implicit_ports = vec![Implicit {
        offset: 3,
        label: "a raw socket".into(),
        precaution: None,
    }];
    let err = h
        .manager
        .create(spec, request("Alpha", ports(3000, 3010), steam_consent()))
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(err.message.contains("3003"), "{}", err.message);
}

#[tokio::test]
async fn duplicate_and_forbidden_names_are_refused() {
    let h = plain_harness(SteamMode::Succeed).await;
    h.store
        .add(json!({ "name": "Alpha", "port": 5000 }))
        .await
        .unwrap();
    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("  Alpha  ", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(err.message.contains("already exists"), "{}", err.message);

    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("__proto__", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap_err();
    assert!(
        err.message.contains("can't be used as a server name"),
        "{}",
        err.message
    );

    let err = h
        .manager
        .create(
            steam_spec(896660),
            request("Bad\nName", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("line break"), "{}", err.message);
}

#[tokio::test]
async fn concurrent_creations_of_one_name_only_one_starts() {
    let h = plain_harness(SteamMode::WaitForCancel).await;
    let spec = steam_spec(896660);
    let (first, second) = tokio::join!(
        h.manager.create(
            spec.clone(),
            request("Alpha", ports(2456, 2458), steam_consent())
        ),
        h.manager
            .create(spec, request("Alpha", ports(2466, 2468), steam_consent())),
    );
    let (ok, err) = match (first, second) {
        (Ok(id), Err(e)) | (Err(e), Ok(id)) => (id, e),
        other => panic!("exactly one creation must start: {other:?}"),
    };
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(
        err.message.contains("already being created"),
        "{}",
        err.message
    );
    h.manager.cancel(&ok);
    wait_done(&h.manager, &ok).await;
}

#[tokio::test]
async fn concurrent_creations_of_one_port_only_one_starts() {
    let h = plain_harness(SteamMode::WaitForCancel).await;
    let spec = steam_spec(896660);
    let first = h
        .manager
        .create(
            spec.clone(),
            request("Alpha", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    wait_for_status(&h.manager, &first, "installing").await;
    let err = h
        .manager
        .create(spec, request("Beta", ports(2456, 2468), steam_consent()))
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::Conflict);
    assert!(err.message.contains("being created"), "{}", err.message);
    h.manager.cancel(&first);
    wait_done(&h.manager, &first).await;
}

#[tokio::test]
async fn slugs_and_job_ids_are_the_node_shapes() {
    assert_eq!(slugify("Valheim Server #2"), "valheim-server-2");
    let h = plain_harness(SteamMode::Succeed).await;
    let id = h
        .manager
        .create(
            steam_spec(896660),
            request("Valheim Server #2", ports(2456, 2458), steam_consent()),
        )
        .await
        .unwrap();
    assert!(id.starts_with("valheim-server-2-"), "{id}");
    wait_done(&h.manager, &id).await;
    assert!(h.servers.join("valheim-server-2").is_dir());
}

// ---- web installs -------------------------------------------------------------------------------------------------

fn web_spec(url: String, bytes: u64, sha256: Option<String>, expect: &[&str]) -> ServerSpec {
    let mut spec = steam_spec(0);
    spec.install = InstallSource::Web(WebSpec {
        label: "Test server".into(),
        hosts: vec!["127.0.0.1".into()],
        kind: WebKind::Zip,
        max_bytes: 1 << 20,
        expect: expect.iter().map(|s| (*s).to_string()).collect(),
        resolver: WebResolver::Fixed {
            url,
            bytes,
            sha1: None,
            sha256,
            version: "1.0".into(),
        },
        extras: Vec::new(),
    });
    spec.entry.remove("updateAppId");
    spec
}

#[tokio::test]
async fn web_zip_install_from_a_local_server() {
    let zip = make_zip(&[("Server.exe", b"exe"), ("data/config.txt", b"cfg")]);
    let addr = serve_body(zip.clone()).await;
    let url = format!("http://127.0.0.1:{}/server.zip", addr.port());
    let net = NetDownloader::loopback_for_tests();
    let h = harness(SteamMode::Succeed, Arc::new(net)).await;

    let spec = web_spec(
        url,
        zip.len() as u64,
        Some(sha256_hex(&zip)),
        &["Server.exe"],
    );
    let id = h
        .manager
        .create(
            spec,
            request(
                "Web One",
                ports(2456, 2458),
                Consent {
                    web: true,
                    ..Consent::default()
                },
            ),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "done", "{:?}", snap.error);
    assert!(h.servers.join("web-one").join("Server.exe").exists());
    assert!(h
        .servers
        .join("web-one")
        .join("data")
        .join("config.txt")
        .exists());
    assert!(
        h.steam.calls.lock().unwrap().is_empty(),
        "a web install never calls SteamCMD"
    );
}

#[tokio::test]
async fn web_download_with_a_wrong_checksum_is_deleted_and_the_folder_removed() {
    let zip = make_zip(&[("Server.exe", b"exe")]);
    let addr = serve_body(zip.clone()).await;
    let url = format!("http://127.0.0.1:{}/server.zip", addr.port());
    let h = harness(
        SteamMode::Succeed,
        Arc::new(NetDownloader::loopback_for_tests()),
    )
    .await;

    let spec = web_spec(url, zip.len() as u64, Some("0".repeat(64)), &["Server.exe"]);
    let id = h
        .manager
        .create(
            spec,
            request(
                "Web Two",
                ports(2456, 2458),
                Consent {
                    web: true,
                    ..Consent::default()
                },
            ),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "error");
    assert!(!h.servers.join("web-two").exists());
}

#[tokio::test]
async fn web_install_needs_consent_and_refuses_an_address_off_the_list() {
    let h = plain_harness(SteamMode::Succeed).await;
    let spec = web_spec("https://127.0.0.1/server.zip".into(), 10, None, &[]);
    let err = h
        .manager
        .create(
            spec.clone(),
            request("Web Three", ports(2456, 2458), Consent::default()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::NotAccepted);
    assert_eq!(err.code, Some("web-download-not-accepted"));
    assert_eq!(err.details.as_ref().unwrap()["label"], "Test server");

    // Plain http is refused for a host that is not the loopback test mode allows, and an off-list host is refused.
    let mut off = spec;
    off.install = InstallSource::Web(WebSpec {
        label: "Test server".into(),
        hosts: vec!["127.0.0.1".into()],
        kind: WebKind::Zip,
        max_bytes: 1 << 20,
        expect: Vec::new(),
        resolver: WebResolver::Fixed {
            url: "https://evil.example/server.zip".into(),
            bytes: 10,
            sha1: None,
            sha256: None,
            version: String::new(),
        },
        extras: Vec::new(),
    });
    // With consent given, the address is checked again inside the job, before anything is downloaded (as in Node).
    let id = h
        .manager
        .create(
            off,
            request(
                "Web Four",
                ports(2456, 2458),
                Consent {
                    web: true,
                    ..Consent::default()
                },
            ),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "error");
    assert!(snap.error.unwrap().contains("not on the list"));
    assert!(!h.servers.join("web-four").exists());
}

// ---- zip installs ---------------------------------------------------------------------------------------------------

fn release_json(tag: &str, asset: &str, url: &str, bytes: &[u8]) -> Value {
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": asset,
            "size": bytes.len(),
            "digest": format!("sha256:{}", sha256_hex(bytes)),
            "browser_download_url": url,
        }],
    })
}

fn zip_spec() -> ServerSpec {
    let mut spec = steam_spec(0);
    spec.entry.remove("updateAppId");
    spec.install = InstallSource::Zip(ZipSpec {
        repo: "acme/mod".into(),
        asset: "Mod.zip".into(),
        max_bytes: 10 * 1024 * 1024,
        expect: Vec::new(),
    });
    spec
}

const RELEASE_API: &str = "https://api.github.com/repos/acme/mod/releases/latest";
const ASSET_URL: &str = "https://github.com/acme/mod/releases/download/v1.0/Mod.zip";

#[tokio::test]
async fn zip_install_refuses_a_zip_slip_archive() {
    let evil = make_zip(&[("../evil.txt", b"escaped"), ("Server.exe", b"exe")]);
    let net = FakeNet::default();
    net.json.lock().unwrap().insert(
        RELEASE_API.into(),
        release_json("v1.0", "Mod.zip", ASSET_URL, &evil),
    );
    net.files
        .lock()
        .unwrap()
        .insert(ASSET_URL.into(), evil.clone());
    let h = harness(SteamMode::Succeed, Arc::new(net)).await;

    let id = h
        .manager
        .create(
            zip_spec(),
            request(
                "Zipped",
                ports(2456, 2458),
                Consent {
                    zip: true,
                    ..Consent::default()
                },
            ),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "error");
    assert!(
        !h.servers.join("evil.txt").exists(),
        "nothing may land outside the folder"
    );
    assert!(
        !h.servers.join("zipped").exists(),
        "the folder the job made is removed"
    );
    assert!(h.store.all().await.is_empty());
}

#[tokio::test]
async fn zip_install_asks_first_and_then_installs_a_clean_archive() {
    let good = make_zip(&[("Mod.dll", b"dll"), ("cfg/mod.json", b"{}")]);
    let net = FakeNet::default();
    net.json.lock().unwrap().insert(
        RELEASE_API.into(),
        release_json("v1.0", "Mod.zip", ASSET_URL, &good),
    );
    net.files
        .lock()
        .unwrap()
        .insert(ASSET_URL.into(), good.clone());
    let h = harness(SteamMode::Succeed, Arc::new(net)).await;

    let err = h
        .manager
        .create(
            zip_spec(),
            request("Zipped", ports(2456, 2458), Consent::default()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, CreateErrorKind::NotAccepted);
    assert_eq!(err.code, Some("zip-download-not-accepted"));
    let details = err.details.unwrap();
    assert_eq!(details["tag"], "v1.0");
    assert!(!h.servers.join("zipped").exists());

    let id = h
        .manager
        .create(
            zip_spec(),
            request(
                "Zipped",
                ports(2456, 2458),
                Consent {
                    zip: true,
                    ..Consent::default()
                },
            ),
        )
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "done", "{:?}", snap.error);
    assert!(h.servers.join("zipped").join("Mod.dll").exists());
}

// ---- shared installs ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn shared_install_reuses_the_sibling_folder_and_is_never_removed() {
    let h = plain_harness(SteamMode::Fail("should not run")).await;
    let sibling = h.servers.join("ark-map");
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("Start_Map.bat"), b"x").unwrap();
    let mut spec = steam_spec(0);
    spec.shared = true;
    spec.sibling_dir = Some(sibling.clone());
    spec.install = InstallSource::Steam {
        app_id: 2430930,
        branch: None,
        mod_name: None,
        linux_takes_windows: false,
    };
    let id = h
        .manager
        .create(spec, request("Ark Two", ports(2456, 2458), steam_consent()))
        .await
        .unwrap();
    let snap = wait_done(&h.manager, &id).await;
    assert_eq!(snap.status, "done", "{:?}", snap.error);
    assert!(
        h.steam.calls.lock().unwrap().is_empty(),
        "a reused install is not installed again"
    );
    assert!(sibling.join("Start_Map.bat").exists());
    assert!(
        !sibling.join(MARKER_FILE).exists(),
        "a shared folder gets no marker"
    );
}

// ---- install steps --------------------------------------------------------------------------------------------------

struct NoSteam;

impl SteamRunner for NoSteam {
    fn app_job(
        &self,
        _job: AppJob,
        _cancel: CancelToken,
        _log: Log,
    ) -> BoxFut<'_, Result<JobReport, SteamError>> {
        Box::pin(async {
            Err(SteamError::Failed {
                message: "not used".into(),
            })
        })
    }

    fn raw_run(
        &self,
        _exe: PathBuf,
        _args: Vec<String>,
        _timeout: Duration,
        _cancel: CancelToken,
    ) -> BoxFut<'_, Result<RunOutput, SteamError>> {
        Box::pin(async {
            Err(SteamError::Failed {
                message: "not used".into(),
            })
        })
    }
}

fn step_ctx<'a>(
    runner: &'a dyn SteamRunner,
    log: &'a (dyn Fn(&str) + Send + Sync),
    warn: &'a (dyn Fn(&str) + Send + Sync),
) -> StepContext<'a> {
    StepContext {
        steamcmd_exe: None,
        runner,
        cancel: CancelToken::new(),
        log,
        warn,
    }
}

#[tokio::test]
async fn install_steps_refuse_paths_outside_the_folder() {
    let root = tempfile::tempdir().unwrap();
    let noop = |_: &str| {};
    let runner = NoSteam;
    let ctx = step_ctx(&runner, &noop, &noop);

    let escape = vec![PackInstallStep::CopyIfMissing {
        from: "../outside.txt".into(),
        to: "a.txt".into(),
        guard: None,
    }];
    let err = run_install_steps(&escape, root.path(), &ctx)
        .await
        .unwrap_err();
    assert!(matches!(err, StepError::Path(_)), "{err:?}");

    let absolute = vec![PackInstallStep::LineSet {
        path: "/etc/passwd".into(),
        set: vec![("a".into(), "b".into())],
        create: None,
    }];
    assert!(matches!(
        run_install_steps(&absolute, root.path(), &ctx)
            .await
            .unwrap_err(),
        StepError::Path(_)
    ));

    let ini = vec![PackInstallStep::IniSet {
        path: "x/../../y.ini".into(),
        section: json!("Net"),
        set: vec![("Port".into(), "1".into())],
        create: true,
    }];
    assert!(matches!(
        run_install_steps(&ini, root.path(), &ctx)
            .await
            .unwrap_err(),
        StepError::Path(_)
    ));
    assert!(!root.path().parent().unwrap().join("outside.txt").exists());
}

#[tokio::test]
async fn install_steps_edit_files_the_way_node_does() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("server.cfg"), "port=1\r\nname=x\r\n").unwrap();
    fs::write(root.path().join("ini.ini"), "[Net]\r\nPort=1\r\n").unwrap();
    fs::write(root.path().join("source.txt"), "data").unwrap();
    let lines: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let log = |m: &str| lines.lock().unwrap().push(m.to_string());
    let noop = |_: &str| {};
    let runner = NoSteam;
    let ctx = step_ctx(&runner, &log, &noop);
    let steps = vec![
        PackInstallStep::LineSet {
            path: "server.cfg".into(),
            set: vec![("port".into(), "9".into())],
            create: None,
        },
        PackInstallStep::IniSet {
            path: "ini.ini".into(),
            section: json!("net"),
            set: vec![("Port".into(), "7".into()), ("Extra".into(), "y".into())],
            create: false,
        },
        PackInstallStep::CopyIfMissing {
            from: "source.txt".into(),
            to: "copied/source.txt".into(),
            guard: None,
        },
        PackInstallStep::CopyIfMissing {
            from: "missing.txt".into(),
            to: "never.txt".into(),
            guard: None,
        },
    ];
    run_install_steps(&steps, root.path(), &ctx).await.unwrap();

    assert_eq!(
        fs::read_to_string(root.path().join("server.cfg")).unwrap(),
        "port=9\r\nname=x\r\n"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("ini.ini")).unwrap(),
        "[Net]\r\nPort=7\r\nExtra=y\r\n"
    );
    assert!(root.path().join("copied").join("source.txt").exists());
    assert!(!root.path().join("never.txt").exists());
    let logged = lines.lock().unwrap().clone();
    assert!(
        logged.iter().any(|l| l.contains("isn't there")),
        "{logged:?}"
    );
}

// ---- XNA prerequisite -----------------------------------------------------------------------------------------------

fn xna_extra(sha256: String, bytes: u64) -> WebExtra {
    WebExtra {
        label: "XNA".into(),
        why: "the server cannot start without it".into(),
        hosts: vec!["download.microsoft.com".into()],
        url: "https://download.microsoft.com/xnafx40_redist.msi".into(),
        kind: "msi".into(),
        bytes,
        sha256,
        signer: "Microsoft Corporation".into(),
        pick: r"^(Microsoft\.Xna\.Framework\.dll|XnaNative\.dll|EULA\.en-US\.txt)$".into(),
        expect: vec!["Microsoft.Xna.Framework.dll".into()],
        into: "1458/Windows".into(),
    }
}

#[tokio::test]
async fn xna_prerequisite_copies_only_the_picked_files() {
    let msi = b"msi!!".to_vec();
    let url = "https://download.microsoft.com/xnafx40_redist.msi";
    let net = FakeNet::default();
    net.files.lock().unwrap().insert(url.into(), msi.clone());
    let extra = xna_extra(sha256_hex(&msi), msi.len() as u64);
    let sig = FakeSig {
        status: "Valid",
        subject: "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, C=US",
    };
    let unpacker = FakeMsi {
        files: vec![
            ("Microsoft.Xna.Framework.dll", b"dll"),
            ("XnaNative.dll", b"native"),
            ("Other.dll", b"other"),
        ],
    };
    let log = |_: &str| {};
    let env = PrereqEnv {
        downloader: &net,
        signature: &sig,
        msi: &unpacker,
        log: &log,
    };
    let install = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();

    let outcome = install_extra(&extra, install.path(), scratch.path(), &env, true)
        .await
        .unwrap();
    assert_eq!(outcome, PrereqOutcome::Installed { copied: 2 });
    let target = install.path().join("1458").join("Windows");
    assert!(target.join("Microsoft.Xna.Framework.dll").exists());
    assert!(target.join("XnaNative.dll").exists());
    assert!(!target.join("Other.dll").exists());

    let not_needed = install_extra(&extra, install.path(), scratch.path(), &env, false)
        .await
        .unwrap();
    assert_eq!(not_needed, PrereqOutcome::NotNeeded);
}

#[tokio::test]
async fn xna_prerequisite_refuses_a_file_not_signed_by_microsoft() {
    let msi = b"msi!!".to_vec();
    let url = "https://download.microsoft.com/xnafx40_redist.msi";
    let net = FakeNet::default();
    net.files.lock().unwrap().insert(url.into(), msi.clone());
    let extra = xna_extra(sha256_hex(&msi), msi.len() as u64);
    let sig = FakeSig {
        status: "Valid",
        subject: "CN=Someone Else, O=Microsoft Corporation Ltd",
    };
    let unpacker = FakeMsi { files: Vec::new() };
    let log = |_: &str| {};
    let env = PrereqEnv {
        downloader: &net,
        signature: &sig,
        msi: &unpacker,
        log: &log,
    };
    let install = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let err = install_extra(&extra, install.path(), scratch.path(), &env, true)
        .await
        .unwrap_err();
    assert!(err.contains("does not carry a valid signature"), "{err}");
    assert!(!install.path().join("1458").exists());
}

// ---- packs ----------------------------------------------------------------------------------------------------------

fn pack_text(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games")
        .join(name);
    fs::read_to_string(path).unwrap()
}

#[test]
fn a_real_pack_gives_its_web_install_listing_and_plan() {
    let pack =
        gp_games::parse_pack(&pack_text("terraria-vanilla.toml"), "terraria-vanilla.toml").unwrap();

    let web = plan::web_install_from_pack(&pack).unwrap().unwrap();
    assert_eq!(web.hosts, vec!["terraria.org".to_string()]);
    assert_eq!(
        web.resolver,
        WebResolver::Terraria {
            version: "1.4.5.8".into()
        }
    );
    assert_eq!(web.extras.len(), 1);
    assert_eq!(web.extras[0].signer, "Microsoft Corporation");

    let spec = gp_install::creation::ServerSpec::from_pack(&pack).unwrap();
    assert!(matches!(spec.install, InstallSource::Web(_)));

    let listing = plan::listing_from_pack(&pack).unwrap();
    assert_eq!(listing["id"], "terraria-vanilla");
    assert_eq!(listing["webInstall"]["hosts"], json!(["terraria.org"]));
    assert!(listing["zipInstall"].is_null());

    let root = tempfile::tempdir().unwrap();
    let mut params = Map::new();
    params.insert("sessionName".into(), json!("World"));
    let planned = plan::plan_pack(&pack, &params, root.path(), "windows").unwrap();
    assert!(planned
        .launch
        .cwd
        .starts_with(&*root.path().to_string_lossy()));
    assert!(planned.secrets_pending.is_empty());
}

#[tokio::test]
async fn terraria_size_lookup_uses_the_downloader_head_request() {
    let pack =
        gp_games::parse_pack(&pack_text("terraria-vanilla.toml"), "terraria-vanilla.toml").unwrap();
    let web = plan::web_install_from_pack(&pack).unwrap().unwrap();
    let net = FakeNet {
        head: Some(12345),
        ..FakeNet::default()
    };
    let found = plan::resolve_web(&web, &net).await.unwrap();
    assert_eq!(found.bytes, 12345);
    assert!(
        found.url.ends_with("terraria-server-1458.zip"),
        "{}",
        found.url
    );
}

#[test]
fn implicit_and_listing_ports_follow_the_node_rule() {
    let items = plan::implicit_ports_of(&[]);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].offset, 1);
    let pack = json!({
        "game": { "id": "x", "name": "X", "type": "x", "requires_eula": false },
        "port": [{ "key": "port", "label": "Game", "default": 1 }],
        "implicit_port": [{ "offset": 2, "label": "query", "precaution": false }],
        "ui": { "fields": [] },
    });
    let listing = plan::listing_from_pack(&pack).unwrap();
    assert_eq!(listing["implicitPorts"].as_array().unwrap().len(), 2);
    assert_eq!(listing["implicitPorts"][0]["offset"], 1);
}

#[test]
fn a_job_id_comes_from_the_panel_only() {
    // The shape check is part of the job route: an id with a path in it is never a job.
    let h = std::thread::Builder::new()
        .spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let h = plain_harness(SteamMode::Succeed).await;
                assert!(h.manager.job("alpha-1/../../x").is_none());
                assert!(h.manager.job("").is_none());
            });
        })
        .unwrap();
    h.join().unwrap();
}

fn script_spec(shared: bool, sibling: Option<PathBuf>) -> ServerSpec {
    let mut spec = steam_spec(896660);
    spec.shared = shared;
    spec.sibling_dir = sibling;
    spec.pack = Some(json!({
        "game": {"id": "valheim", "name": "Valheim", "type": "valheim", "method": "process"},
        "launch": {"exe": "server.exe", "cwd": "bin", "args": ["-port", "{port}", "-motd", "50% off"]},
        "entry": {"start_script": "Start_Server.bat"},
        "port": [{"key": "port", "label": "Game port", "default": 2456}],
    }));
    spec
}

/// The script is the panel's own file: not the name the pack gives, which a game may ship under, and one per server,
/// because servers that share an install share its folder.
#[tokio::test]
async fn a_pack_server_gets_a_start_script_of_its_own() {
    let h = plain_harness(SteamMode::Succeed).await;
    let mut sibling = None;
    for (name, port) in [("Alpha", 2456), ("Beta", 2466), ("beta!", 2476)] {
        let id = h
            .manager
            .create(
                script_spec(true, sibling.clone()),
                request(name, ports(port, port + 2), steam_consent()),
            )
            .await
            .unwrap();
        let snap = wait_done(&h.manager, &id).await;
        assert_eq!(snap.status, "done", "{:?}", snap.error);
        let servers = read_json(&h.store_file())["servers"].clone();
        let first = servers[0]["installDir"].as_str().unwrap();
        sibling = Some(PathBuf::from(first.trim_end_matches(['/', '\\'])));
    }

    let servers = read_json(&h.store_file())["servers"].clone();
    let scripts: Vec<PathBuf> = (0..3)
        .map(|i| PathBuf::from(servers[i]["startScriptPath"].as_str().unwrap()))
        .collect();
    let names: Vec<_> = scripts.iter().map(|p| p.file_name().unwrap()).collect();
    assert_eq!(
        names,
        [
            "GodlyPanel_alpha.bat",
            "GodlyPanel_beta.bat",
            "GodlyPanel_beta_2.bat"
        ]
    );
    for (script, (name, port)) in
        scripts
            .iter()
            .zip([("Alpha", 2456), ("Beta", 2466), ("beta!", 2476)])
    {
        let title = name.replace('!', "");
        assert_eq!(
            fs::read_to_string(script).unwrap(),
            format!("@echo off\r\ncd /d \"%~dp0bin\"\r\nstart /MIN \"{title}\" server.exe -port {port} -motd \"50%% off\"\r\n")
        );
    }
    assert!(!scripts[0].with_file_name("Start_Server.bat").exists());
}
