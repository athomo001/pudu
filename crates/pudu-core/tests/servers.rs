//! Los protocolos contra servidores reales:
//! `docker compose -f crates/pudu-core/tests/servers/compose.yml up -d --build`
//! `cargo test -p pudu-core --test servers -- --ignored`

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pudu_core::db;
use pudu_core::desktop::{self, Input, Key, Shared};
use pudu_core::files::{self, Existing, Server, Store};
use pudu_core::model::{Secret, Target, TunnelKind};
use pudu_core::monitor;
use pudu_core::net;
use pudu_core::ssh;
use pudu_core::ssh::{Remote, Session, SshError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

const PASSWORD: &str = "prueba-123";

fn target(host: &str, port: u16, user: &str) -> Target {
    Target {
        host: host.into(),
        port,
        user: user.into(),
        secret: Some(Secret::Password(PASSWORD.into())),
        key_file: None,
    }
}

/// Salto SSH del contenedor `varios`; desde él se ven los demás por su nombre.
fn jump() -> Target {
    target("127.0.0.1", 22022, "tester")
}

/// Repite hasta aceptar cada huella nueva, como haría el usuario.
async fn trusting<T, F: Future<Output = Result<T, SshError>>>(
    known: &mut BTreeMap<String, String>,
    work: impl Fn(BTreeMap<String, String>) -> F,
) -> (T, usize) {
    for asked in 0..4 {
        match work(known.clone()).await {
            Ok(value) => return (value, asked),
            Err(SshError::UnknownHost { host, key, .. }) => {
                known.insert(host, key);
            }
            Err(error) => panic!("{error}"),
        }
    }
    panic!("se siguió pidiendo confirmación");
}

async fn files(store: impl Fn(Option<String>) -> Store, endpoint: &str, folder: &str) {
    let mut known = BTreeMap::new();
    let ((path, entries), asked) = trusting(&mut known, |known| {
        let store = store(known.get(&format!("tls:{endpoint}")).cloned());
        async move { store.list(folder).await }
    })
    .await;
    assert!(
        entries.iter().any(|e| e.name == "saludo.txt"),
        "{entries:?}"
    );
    let expected = if endpoint.is_empty() { 0 } else { 1 };
    assert_eq!(asked, expected, "confirmaciones de certificado");

    let store = store(known.get(&format!("tls:{endpoint}")).cloned());
    let local = tempfile::tempdir().unwrap();
    let (source, copy) = (local.path().join("a"), local.path().join("b"));
    let content = vec![b'p'; 200_000];
    std::fs::write(&source, &content).unwrap();
    let remote = format!(
        "{}/subido {}.bin",
        path.trim_end_matches('/'),
        endpoint.len()
    );
    let from = tokio::fs::File::open(&source).await.unwrap();
    store
        .upload(&remote, 0, from, content.len() as u64)
        .await
        .unwrap();
    let mut to = tokio::fs::File::create(&copy).await.unwrap();
    store.download(&remote, 0, &mut to).await.unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), content);
    round_trip(&store, &path).await;
}

/// Carpeta completa de ida y vuelta, renombrar y borrar.
async fn round_trip(store: &Store, path: &str) {
    let local = tempfile::tempdir().unwrap();
    let inside = local.path().join("pudu dir/con 'comillas'");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::write(inside.join("año $x.bin"), vec![7u8; 90_000]).unwrap();
    std::fs::create_dir(local.path().join("vuelta")).unwrap();
    let at = |p: &str| local.path().join(p).to_string_lossy().replace('\\', "/");
    // Restos de una ejecución anterior que se cortó.
    for name in ["pudu dir", "pudu otro"] {
        let _ = store.remove(&files::child(path, name), true).await;
    }
    let done = Arc::new(AtomicU64::new(0));
    let (_, entries) = Store::Local.list(&at("")).await.unwrap();
    let entry = entries.iter().find(|e| e.name == "pudu dir").unwrap();
    files::copy(
        &Store::Local,
        &at(""),
        entry,
        store,
        path,
        Existing::Refuse,
        done.clone(),
    )
    .await
    .unwrap();
    assert_eq!(done.load(Ordering::Relaxed), 90_000);
    files::copy(
        store,
        path,
        entry,
        &Store::Local,
        &at("vuelta"),
        Existing::Refuse,
        done,
    )
    .await
    .unwrap();
    let back = std::fs::read(
        local
            .path()
            .join("vuelta/pudu dir/con 'comillas'/año $x.bin"),
    );
    assert_eq!(back.unwrap(), vec![7u8; 90_000]);
    let (from, to) = (
        files::child(path, "pudu dir"),
        files::child(path, "pudu otro"),
    );
    store.rename(&from, &to).await.unwrap();
    store.remove(&to, true).await.unwrap();
    replace_resume_and_mode(store, path).await;
    let (_, entries) = store.list(path).await.unwrap();
    assert!(!entries.iter().any(|e| e.name.starts_with("pudu ")));
}

async fn replace_resume_and_mode(store: &Store, path: &str) {
    const NAME: &str = "pudu parte.bin";
    let local = tempfile::tempdir().unwrap();
    let folder = local.path().to_string_lossy().replace('\\', "/");
    let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(local.path().join(NAME), &content).unwrap();
    let (_, entries) = Store::Local.list(&folder).await.unwrap();
    let entry = entries[0].clone();
    let remote = files::child(path, NAME);
    let part = format!("{remote}.{:x}-{:x}.pudu-part", entry.size, entry.modified);
    // Restos de una ejecución anterior.
    for old in [&remote, &part] {
        let _ = store.remove(old, false).await;
    }
    let copy = |existing| {
        let (folder, entry) = (folder.clone(), entry.clone());
        async move {
            let done = Arc::new(AtomicU64::new(0));
            files::copy(&Store::Local, &folder, &entry, store, path, existing, done).await
        }
    };
    let read = || async {
        let mut out = Vec::new();
        store.download(&remote, 0, &mut out).await.unwrap();
        out
    };
    // Subida cortada: queda la primera parte y se continúa.
    store
        .upload(
            &part,
            0,
            std::io::Cursor::new(content[..100_000].to_vec()),
            100_000,
        )
        .await
        .unwrap();
    copy(Existing::Refuse).await.unwrap();
    assert_eq!(read().await, content, "subida reanudada");

    // Descarga cortada.
    std::fs::create_dir(local.path().join("abajo")).unwrap();
    let below = format!("{folder}/abajo");
    let (_, listed) = store.list(path).await.unwrap();
    let found = listed.iter().find(|e| e.name == NAME).unwrap().clone();
    std::fs::write(
        format!(
            "{below}/{NAME}.{:x}-{:x}.pudu-part",
            found.size, found.modified
        ),
        &content[..100_000],
    )
    .unwrap();
    let done = Arc::new(AtomicU64::new(0));
    files::copy(
        store,
        path,
        &found,
        &Store::Local,
        &below,
        Existing::Refuse,
        done,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(format!("{below}/{NAME}")).unwrap(),
        content,
        "descarga reanudada"
    );

    assert!(copy(Existing::Refuse).await.is_err());
    if store.can_set_mode() {
        store.set_mode(&remote, 0o600).await.unwrap();
    }
    std::fs::write(local.path().join(NAME), b"nuevo").unwrap();
    copy(Existing::Replace).await.unwrap();
    assert_eq!(read().await, b"nuevo");
    let (_, listed) = store.list(path).await.unwrap();
    let found = listed.iter().find(|e| e.name == NAME).unwrap();
    if store.can_set_mode() {
        assert_eq!(found.mode, Some(0o600), "conserva los permisos");
    }
    assert!(
        !listed
            .iter()
            .any(|e| e.name.ends_with(".pudu-old") || e.name.starts_with("pudu parte.bin.5-"))
    );
    store.remove(&remote, false).await.unwrap();
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn sftp_and_scp() {
    let mut known = BTreeMap::new();
    let (remote, _) = trusting(&mut known, |known| async move {
        ssh::open(&[jump()], |host| known.get(host).cloned()).await
    })
    .await;
    for store in [Store::Sftp(remote.clone()), Store::Scp(remote.clone())] {
        let (path, _) = store.list(".").await.unwrap();
        round_trip(&store, &path).await;
    }
    // Sin elevar no se puede escribir en una carpeta de root; con sudo sí, y hereda su dueño.
    assert!(remote.elevate("mala").await.is_err());
    let root = remote.elevate(PASSWORD).await.unwrap();
    assert!(
        Store::Sftp(remote.clone())
            .make_dir("/srv/pudu-no")
            .await
            .is_err()
    );
    for store in [Store::Sftp(root.clone()), Store::Scp(root.clone())] {
        round_trip(&store, "/srv").await;
    }
    let local = tempfile::tempdir().unwrap();
    let file = local.path().join("conf");
    std::fs::write(&file, "x").unwrap();
    let _ = root
        .exec("rm -rf /srv/web; mkdir /srv/web; chown tester /srv/web")
        .await;
    let from = tokio::fs::File::open(&file).await.unwrap();
    Store::Scp(root.clone())
        .upload("/srv/web/conf", 0, from, 1)
        .await
        .unwrap();
    let owner = root.exec("stat -c %U /srv/web/conf").await.unwrap();
    assert_eq!(owner.trim(), "tester");
}

fn server(address: &str, port: u16, pinned: Option<String>) -> Arc<Server> {
    Arc::new(Server {
        address: address.into(),
        port,
        user: "tester".into(),
        password: PASSWORD.into(),
        pinned,
    })
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn ftps_and_plain_ftp() {
    files(
        |pinned| Store::Ftp(server("localhost", 22021, pinned)),
        "localhost:22021",
        ".",
    )
    .await;
    files(
        |pinned| Store::Ftp(server("ftp://localhost", 22021, pinned)),
        "",
        ".",
    )
    .await;
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn webdav() {
    files(
        |pinned| Store::WebDav(server("https://localhost:28443/", 443, pinned)),
        "localhost:28443",
        "/",
    )
    .await;
}

async fn database(address: &str, user: &str, password: &str, through: bool) {
    let mut known = BTreeMap::new();
    let (mut db, _) = trusting(&mut known, |known| {
        let mut route = vec![target("", 0, user)];
        if through {
            route.insert(0, jump());
        }
        async move { db::connect(address, route, password.into(), &known).await }
    })
    .await;
    db.query("DROP TABLE IF EXISTS pudu_test", true)
        .await
        .unwrap();
    db.query("CREATE TABLE pudu_test (n int, t varchar(20))", true)
        .await
        .unwrap();
    db.query("INSERT INTO pudu_test VALUES (7, 'pudú')", true)
        .await
        .unwrap();
    let tables = db.tables().await.unwrap();
    let table = tables.iter().find(|t| t.ends_with("pudu_test")).unwrap();
    let preview = db.preview(table);
    let grid = db.query(&preview, false).await.unwrap();
    assert_eq!(grid.columns, ["n", "t"]);
    assert_eq!(grid.rows, [["7", "pudú"]]);
    // Solo lectura: ni escribir directamente ni colar una segunda sentencia.
    for sql in [
        "DELETE FROM pudu_test",
        "DROP TABLE pudu_test",
        "SELECT 1; DELETE FROM pudu_test",
        "COMMIT",
    ] {
        let _ = db.query(sql, false).await;
    }
    let count = db
        .query("SELECT count(*) FROM pudu_test", false)
        .await
        .unwrap();
    assert_eq!(count.rows, [["1"]], "la tabla cambió en solo lectura");
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn postgres() {
    let address = "postgres://postgres@localhost:25433/postgres";
    database(address, "", PASSWORD, false).await;
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn postgres_through_ssh() {
    database(
        "postgres://postgres@postgres:5432/postgres",
        "",
        PASSWORD,
        true,
    )
    .await;
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn mariadb_direct_and_through_ssh() {
    database("mysql://root@localhost:23306/app", "", PASSWORD, false).await;
    database("mysql://root@mariadb:3306/app", "", PASSWORD, true).await;
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn sql_server() {
    database("sqlserver://sa@localhost:21433", "", "Prueba-123456", false).await;
}

/// Espera a que la imagen cumpla la condición.
async fn wait_for(screen: &Shared, ready: impl Fn(u16, &[u8]) -> bool) -> bool {
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let screen = screen.lock().unwrap();
        if ready(screen.width, &screen.pixels) {
            return true;
        }
    }
    false
}

async fn vnc(route: Vec<Target>) {
    let mut known = BTreeMap::new();
    let (link, _) = trusting(&mut known, |known| {
        let route = &route;
        async move { net::open(route, &known).await }
    })
    .await;
    let screen = Shared::default();
    let (input, commands) = mpsc::unbounded_channel();
    let session = desktop::vnc(link, PASSWORD.into(), screen.clone(), commands);
    // La sesión termina al soltar `input`, al final del guion.
    let script = async move {
        // El fondo del escritorio de prueba es #336699 (en memoria, BGRA).
        let painted = wait_for(&screen, |width, pixels| {
            width == 640 && pixels.chunks(4).any(|p| p == [0x99, 0x66, 0x33, 255])
        })
        .await;
        input.send(Input::Move { x: 10, y: 10 }).unwrap();
        for down in [true, false] {
            let key = Key::Char('a');
            input.send(Input::Key { key, down }).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!input.is_closed(), "la sesión cayó tras enviar entrada");
        painted
    };
    let (ended, painted) = tokio::join!(session, script);
    ended.unwrap();
    assert!(painted, "no llegó la imagen");
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn vnc_direct_and_through_ssh() {
    vnc(vec![target("127.0.0.1", 25900, "")]).await;
    vnc(vec![jump(), target("127.0.0.1", 5900, "")]).await;
}

/// Ejecuta `script` dentro del escritorio de prueba sin detener al cliente.
async fn inside(display: &str, script: &str) -> String {
    let user: &[&str] = if display == ":9" {
        &[]
    } else {
        &["-u", "tester"]
    };
    let mut command = std::process::Command::new("docker");
    command
        .arg("exec")
        .args(user)
        .args(["pudu-test-varios-1", "sh", "-c"])
        .arg(format!("export DISPLAY={display}; {script}"));
    let output = tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// El texto viaja en los dos sentidos.
async fn clipboard(input: &mpsc::UnboundedSender<Input>, screen: &Shared, display: &str) {
    let sleep = || tokio::time::sleep(Duration::from_millis(1500));
    sleep().await;
    input.send(Input::Clipboard("desde pudu".into())).unwrap();
    sleep().await;
    let pasted = inside(display, "timeout 5 xclip -o -selection clipboard").await;
    assert_eq!(pasted, "desde pudu", "local -> remoto");
    inside(
        display,
        "printf 'desde remoto' | xclip -i -selection clipboard >/dev/null 2>&1",
    )
    .await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if screen.lock().unwrap().clipboard.as_deref() == Some("desde remoto") {
            return;
        }
    }
    panic!("remoto -> local: {:?}", screen.lock().unwrap().clipboard);
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn rdp() {
    let screen = Shared::default();
    let run = |pinned: Option<String>, screen: Shared| async move {
        let route = [target("localhost", 23389, "tester")];
        let known = BTreeMap::new();
        let (input, commands) = mpsc::unbounded_channel();
        let options = desktop::Rdp {
            host: "localhost".into(),
            port: 23389,
            user: "tester".into(),
            password: PASSWORD.into(),
            pinned,
            size: (1024, 768),
        };
        let shown = screen.clone();
        let session = desktop::rdp(
            async || net::open(&route, &known).await,
            options,
            screen.clone(),
            commands,
        );
        let script = async move {
            let painted = wait_for(&screen, |width, pixels| {
                width > 0 && pixels.chunks(4).any(|p| p[..3].iter().any(|c| *c != 0))
            })
            .await;
            for down in [true, false] {
                let key = Key::Enter;
                let _ = input.send(Input::Key { key, down });
            }
            if painted {
                clipboard(&input, &shown, ":10").await;
            }
            painted
        };
        tokio::pin!(session, script);
        tokio::select! {
            // Si la sesión acaba antes, es un error (certificado o contraseña).
            ended = &mut session => ended.map(|()| false),
            painted = &mut script => Ok(painted),
        }
    };
    let pinned = match run(None, screen.clone()).await {
        Err(SshError::UnknownHost { key, .. }) => key,
        other => panic!("se esperaba pedir confirmación: {other:?}"),
    };
    assert!(
        run(Some(pinned), screen).await.unwrap(),
        "no llegó la imagen"
    );
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn port_forwarding() {
    let mut known = BTreeMap::new();
    let (session, _) = trusting(&mut known, |known| async move {
        Session::connect(&[jump()], |host| known.get(host).cloned(), 80, 24).await
    })
    .await;
    let (sender, receiver) = mpsc::unbounded_channel();
    let running = tokio::spawn(session.run(receiver, |_| {}));
    let listener = net::forward(Remote::new(sender.clone()), 0, "localhost".into(), 5900)
        .await
        .unwrap();
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", listener.port))
        .await
        .unwrap();
    let mut greeting = [0; 4];
    socket.read_exact(&mut greeting).await.unwrap();
    assert_eq!(&greeting, b"RFB ");
    drop(listener);
    running.abort();
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn saved_tunnels() {
    let mut known = BTreeMap::new();
    let (session, _) = trusting(&mut known, |known| async move {
        Session::connect(&[jump()], |host| known.get(host).cloned(), 80, 24).await
    })
    .await;
    drop(session);
    // SOCKS: el destino lo elige el cliente y se resuelve en el servidor.
    let socks = net::start(&[jump()], &known, TunnelKind::Dynamic, 0, "")
        .await
        .unwrap();
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", socks.port))
        .await
        .unwrap();
    let request = [&[5, 1, 0, 5, 1, 0, 3, 9][..], b"localhost", &[0x17, 0x0c]].concat();
    socket.write_all(&request).await.unwrap();
    let mut answer = [0; 16];
    socket.read_exact(&mut answer).await.unwrap();
    assert_eq!((answer[3], &answer[12..]), (0, &b"RFB "[..]));
    // Remoto: lo que llega al puerto del servidor vuelve a un servicio de aquí.
    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = format!("127.0.0.1:{}", service.local_addr().unwrap().port());
    let reverse = net::start(&[jump()], &known, TunnelKind::Remote, 0, &here)
        .await
        .unwrap();
    let back = ssh::open(&[jump()], |host| known.get(host).cloned())
        .await
        .unwrap();
    let mut stream = back
        .forward("127.0.0.1".into(), reverse.port)
        .await
        .unwrap();
    let (mut accepted, _) = service.accept().await.unwrap();
    accepted.write_all(b"pudu").await.unwrap();
    let mut got = [0; 4];
    stream.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"pudu");
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn linux_monitor_ports_processes_and_kill() {
    let mut known = BTreeMap::new();
    let (session, _) = trusting(&mut known, |known| async move {
        Session::connect(&[jump()], |host| known.get(host).cloned(), 80, 24).await
    })
    .await;
    drop(session);
    let remote = ssh::open(&[jump()], |host| known.get(host).cloned())
        .await
        .unwrap();
    assert!(!monitor::is_windows(&remote).await);
    let banner = remote.banner().await;
    assert!(banner.starts_with("SSH-2.0-"), "{banner:?}");
    assert_eq!(monitor::device_by_banner(&banner), None);
    let sample = monitor::sample(&remote, false).await.unwrap();
    assert!(
        sample.mem_total > 0 && sample.ports.contains(&5900),
        "{:?}",
        sample.ports
    );
    let pid = remote
        .exec("sleep 60 >/dev/null 2>&1 & echo $!")
        .await
        .unwrap();
    let pid: u32 = pid.trim().parse().unwrap();
    let running = |list: Vec<monitor::Process>| list.iter().any(|p| p.pid == pid);
    assert!(running(monitor::processes(&remote, false).await.unwrap()));
    remote
        .exec(&monitor::kill_command(pid, false, false))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!running(monitor::processes(&remote, false).await.unwrap()));
}

#[tokio::test]
#[ignore = "necesita los contenedores de prueba"]
async fn persistent_shell_without_tmux_falls_back_and_os_is_detected() {
    let mut known = BTreeMap::new();
    let (session, _) = trusting(&mut known, |known| async move {
        let find = |host: &str| known.get(host).cloned();
        Session::connect_in(&[jump()], find, 80, 24, Some("pudu-1")).await
    })
    .await;
    let (sender, receiver) = mpsc::unbounded_channel();
    let (output, mut seen) = mpsc::unbounded_channel();
    let running = tokio::spawn(session.run(receiver, move |bytes| {
        let _ = output.send(bytes.to_vec());
    }));
    sender
        .send(ssh::Input::Data(b"echo pudu-$((40+2))\n".to_vec()))
        .ok()
        .unwrap();
    let mut text = Vec::new();
    let answered = async {
        while !String::from_utf8_lossy(&text).contains("pudu-42") {
            text.extend(seen.recv().await.expect("la sesión se cerró"));
        }
    };
    tokio::time::timeout(Duration::from_secs(10), answered)
        .await
        .unwrap();
    let sample = monitor::sample(&Remote::new(sender.clone()), false)
        .await
        .unwrap();
    assert!(!sample.os.is_empty(), "sin distribución");
    running.abort();
}
