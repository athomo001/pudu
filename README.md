<p align="center">
  <img src="assets/pudu.png" width="140" alt="Mascota de Pudu: un pudú en pixel art">
</p>

<h1 align="center">Pudu</h1>

<p align="center"><b>Español</b> · <a href="README.en.md">English</a></p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img alt="Rust" src="https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white"></a>
  <a href="https://www.gpui.rs/"><img alt="GPUI" src="https://img.shields.io/badge/GPUI-e28743?style=for-the-badge"></a>
  <a href="https://tokio.rs/"><img alt="Tokio" src="https://img.shields.io/badge/Tokio-463103?style=for-the-badge"></a>
  <a href="https://github.com/Eugeny/russh"><img alt="russh" src="https://img.shields.io/badge/SSH-russh-2f6f5e?style=for-the-badge"></a>
  <a href="https://github.com/Devolutions/IronRDP"><img alt="IronRDP" src="https://img.shields.io/badge/RDP-IronRDP-35618f?style=for-the-badge"></a>
  <a href="https://github.com/HsuJv/vnc-rs"><img alt="vnc-rs" src="https://img.shields.io/badge/VNC-vnc--rs-7a4b8c?style=for-the-badge"></a>
  <a href="https://sqlite.org/"><img alt="SQLite" src="https://img.shields.io/badge/SQLite-003B57?style=for-the-badge&logo=sqlite&logoColor=white"></a>
</p>

<p align="center">
  <a href="https://github.com/sponsors/athomo001"><img alt="Patrocinar" src="https://img.shields.io/badge/Patrocinar-db2777?style=for-the-badge&logo=githubsponsors&logoColor=white"></a>
</p>


Un solo programa para entrar a tus servidores: terminal SSH, escritorio remoto, archivos y bases de datos. Escrito en Rust con [GPUI](https://www.gpui.rs/). Local, sin cuenta y sin telemetría: los hosts y secretos se guardan cifrados en tu equipo.

> **En desarrollo.** Probado a mano solo en Windows 11. Revisa [el estado](#estado) antes de confiarle algo importante.

![Hosts ordenados en carpetas por grupo](docs/img/hosts.png)

## Qué hace

| | |
|---|---|
| **Terminal** | SSH con verificación de huella, contraseña, clave privada y saltos (ProxyJump). Terminal local. Monitor, procesos, Docker, puertos, historial, snippets y notas al costado. |
| **Túneles** | Túneles guardados (local, remoto y SOCKS5) que se encienden sin abrir una terminal y reconectan solos. |
| **Escritorio remoto** | RDP y VNC dentro de la ventana, con teclado, ratón y **portapapeles de texto compartido**. |
| **Archivos** | Dos paneles: SFTP, SCP, FTP/FTPS, WebDAV y este equipo, con `sudo` cuando hace falta. |
| **Bases de datos** | PostgreSQL, MySQL/MariaDB, SQL Server y SQLite, en solo lectura mientras no actives la escritura. |
| **Seguridad** | Vaults cifrados (Argon2id + XChaCha20-Poly1305), bloqueo manual y por inactividad. |

### Archivos en dos paneles

![Copiando como administrador entre dos paneles](docs/img/archivos.png)

- Arrastra de un panel a otro (o desde el Explorador de Windows). Carpetas completas, cola con progreso y cancelación.
- **Como administrador** abre el panel con `sudo`, sin hacer `chmod` a nada. Lo que creas ahí toma el dueño de su carpeta.
- Si el servidor no tiene SFTP (routers, Dropbear), usa SCP.
- Nunca sobrescribe.

### Grupos como carpetas

![Un grupo abierto con sus máquinas](docs/img/grupos.png)

- Un grupo con varias máquinas se ve como una sola miniatura. Al abrirlo aparecen al centro; se cierra con un clic afuera o con `Esc`.
- Un grupo con una sola máquina muestra la máquina directamente.
- ¿Prefieres todo a la vista? Cambia a **Secciones**, junto al buscador. La elección se recuerda.
- Arrastra una máquina sobre un grupo para moverla ahí.
- Escribe un nombre nuevo en «Grupo» al crear o editar un host y el grupo se crea solo.
- «CDC», «cdc» y «Cdc» son el mismo grupo; las tildes tampoco cuentan.

### Terminal y hosts

| Edición sin perder de vista los hosts | Terminal con monitor |
|---|---|
| ![Panel lateral de edición](docs/img/editar.png) | ![Terminal local y monitor](docs/img/monitor.png) |

## Instalar (x86_64)

Todo está en [**Releases**](https://github.com/athomo001/pudu/releases).

| Sistema | Archivo |
|---|---|
| Windows | `.msi` (instalador) o `.exe` (portátil) |
| Debian, Ubuntu 22.04 o posterior | `sudo apt install ./pudu-<versión>-amd64.deb` |
| Fedora y derivadas | `sudo dnf install ./pudu-<versión>-x86_64.rpm` |
| Cualquier Linux | `chmod +x pudu-<versión>-x86_64.AppImage` y ejecutarlo |

Linux necesita Vulkan. Todavía nada está firmado: Windows SmartScreen mostrará un aviso.

Pudu busca solo las versiones nuevas en Releases, las descarga, comprueba su huella SHA-256 y pregunta si quieres instalarlas. Se apaga en **Ajustes**.

## Cómo se usa

1. Crea un vault (con contraseña maestra, o con la clave guardada en Windows).
2. **Nuevo host**, o importa los que ya tienes.
3. Doble clic o «Conectar». Para algo puntual, la conexión rápida admite `usuario@host`, `rdp://usuario@host` y `vnc://host`.

**Terminal:** al seleccionar texto se copia al soltar el ratón. Copiar `Ctrl+Shift+C`, pegar con clic derecho, `Ctrl+V`, `Ctrl+Shift+V` o `Shift+Insert`.

**Portapapeles en RDP y VNC:** lo que copias aquí llega al remoto cuando usas su pestaña, y lo que copias allá llega a tu equipo. Solo texto. Ten presente que el equipo remoto puede leerlo.

**Sudo:** la contraseña que funcionó se recuerda en memoria, por host, hasta que bloqueas o cierras Pudu. No se escribe en disco.

### Importar conexiones

«Archivo JSON o CSV» y «~/.ssh/config» muestran una vista previa antes de guardar.

- CSV con encabezados (`,`, `;` o tabulador): `name,host,port,username,password,protocol,notes`. Solo `host` (o `url`) es obligatoria.
- JSON: lista de objetos con esos campos, o un objeto con `connections` o `hosts`.
- No se importan carpetas, etiquetas ni snippets; la vista previa dice qué se omitió. Los respaldos cifrados no se abren.

## Estado

| Área | Estado |
|---|---|
| SSH, terminal, vaults, hosts, importación | Funciona en Windows |
| RDP, VNC, FTP/FTPS, WebDAV, SCP, bases de datos, puertos | Probado contra servidores en contenedores (no contra Windows Server ni macOS) |
| RDP | Sin audio, unidades ni Kerberos; portapapeles solo texto; resolución elegible en la pestaña (cambiarla reconecta) |
| VNC | Contraseña VNC o sin autenticación; sin VeNCrypt (usa un salto SSH). Las tildes pueden llegar mal al portapapeles según el servidor |
| SQL Server en solo lectura | El servidor no lo garantiza: Pudu solo admite `SELECT`/`WITH`. Usa un usuario de solo lectura |
| Archivos | Sobrescribe preguntando antes; una copia cortada sigue con «Reintentar» (subir por WebDAV empieza de cero; entre dos servidores se vuelve a descargar); permisos `chmod` de un elemento a la vez; hasta 3 copias simultáneas. `sudo` probado solo en Alpine |
| Divisiones | Hasta 4 paneles, todos en fila o todos en columna |
| Sesiones persistentes | Requieren `tmux` en el host (Linux); con él, el historial se recorre con sus atajos |
| Iconos de distribución | Iniciales y color por sistema, sin logotipos; se detecta al conectar |
| Sincronizar | Por carpeta compartida (OneDrive, Dropbox…), sin fusión: si dos equipos guardan a la vez, gana el servicio de la carpeta |
| Linux | Compila y se empaqueta (x86_64); la ventana no se ha probado |
| macOS | Sin compilar ni probar |

## Compilar

Necesita Rust (la versión la fija `rust-toolchain.toml`).

```sh
cargo run --release -p pudu
cargo test
```

Las pruebas contra servidores reales (SSH, FTP, WebDAV, VNC, RDP y bases de datos) necesitan Docker:

```sh
docker compose -f crates/pudu-core/tests/servers/compose.yml up -d --build
cargo test -p pudu-core --test servers -- --ignored
docker compose -f crates/pudu-core/tests/servers/compose.yml down -v
```

Para el MSI, con [WiX 3](https://github.com/wixtoolset/wix3/releases) instalado: `pwsh installer/build-msi.ps1`.

La variable `PUDU_DATA_DIR` cambia la carpeta de datos (útil para pruebas).

Para los paquetes de Linux (en Ubuntu 22.04): `sudo sh installer/linux-deps.sh` y luego `sh installer/build-linux.sh`.

### Versiones

Cada subida de código a `main` publica una versión sola, sumando 1 al último número. Los cambios solo de documentación (`.md`, `docs/`) no publican nada. Para saltar de versión mayor o menor, escríbela en `crates/pudu/Cargo.toml`.

## Decisiones provisionales

- Argon2id con 64 MiB y 3 iteraciones; cada vault tiene su propia clave aleatoria.
- Las huellas de hosts aceptadas se guardan dentro del vault.
- El modo sin contraseña exige un almacén de credenciales del sistema: no hay respaldo en archivo.
- Las contraseñas escritas en la interfaz no se borran de memoria de forma garantizada.

## Apoyar el proyecto

Pudu funciona completo sin pagar. Si te sirve, puedes apoyar su desarrollo:

<p>
  <a href="https://github.com/sponsors/athomo001"><img alt="Patrocinar" src="https://img.shields.io/badge/Patrocinar-db2777?style=for-the-badge&logo=githubsponsors&logoColor=white"></a>
</p>

## Licencia

Aún sin licencia: todos los derechos reservados.
