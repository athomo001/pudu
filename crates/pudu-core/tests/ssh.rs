//! Conexión real contra un servidor SSH en el mismo proceso.

use std::sync::Arc;

use pudu_core::model::{Secret, Target};
use pudu_core::ssh::{Input, Remote, Session, SshError, host_id};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{self, Auth, ChannelOpenHandle, Msg};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

struct Echo;

impl server::Handler for Echo {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == "buena" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, command.to_vec())?;
        session.exit_status_request(channel, 0)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        if data == b"exit" {
            session.close(channel)?;
        }
        Ok(())
    }
}

fn key(seed: u8) -> PrivateKey {
    Ed25519Keypair::from_seed(&[seed; 32]).into()
}

async fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut config = server::Config::default();
    config.keys.push(key(1));
    config.auth_rejection_time = std::time::Duration::ZERO;
    let config = Arc::new(config);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(running) = server::run_stream(config, stream, Echo).await {
                    let _ = running.await;
                }
            });
        }
    });
    port
}

fn target(port: u16, password: &str) -> Target {
    Target {
        host: "127.0.0.1".into(),
        port,
        user: "u".into(),
        secret: Some(Secret::Password(password.into())),
        key_file: None,
    }
}

#[tokio::test]
async fn verifies_host_key_authenticates_and_echoes() {
    let port = serve().await;
    let route = [target(port, "buena")];
    let connect = |known: Option<String>| Session::connect(&route, move |_| known.clone(), 80, 24);

    let Err(SshError::UnknownHost {
        host,
        key: presented,
        fingerprint,
    }) = connect(None).await
    else {
        panic!("un host nuevo debe pedir confirmación");
    };
    assert_eq!(host, host_id(&route[0]));
    assert!(fingerprint.starts_with("SHA256:"));

    let other = self::key(2).public_key().to_openssh().unwrap();
    assert!(matches!(
        connect(Some(other)).await,
        Err(SshError::KeyChanged { .. })
    ));

    let wrong = [target(port, "mala")];
    let known = presented.clone();
    let result = Session::connect(&wrong, move |_| Some(known.clone()), 80, 24).await;
    assert!(matches!(result, Err(SshError::Auth(_))));

    let session = connect(Some(presented)).await.unwrap();
    let (send, receive) = mpsc::unbounded_channel();
    send.send(Input::Resize {
        cols: 100,
        rows: 30,
    })
    .unwrap();
    let remote = Remote::new(send.clone());
    let mut output = Vec::new();
    let side = async {
        // Un comando lateral sobre la misma conexión, y luego se cierra la shell.
        assert_eq!(remote.exec("uname").await.unwrap(), "uname");
        send.send(Input::Data(b"exit".to_vec())).unwrap();
    };
    let (ran, ()) = tokio::join!(
        session.run(receive, |bytes| output.extend_from_slice(bytes)),
        side
    );
    ran.unwrap();
    assert_eq!(output, b"exit");
}
