//! One viewer's control connection (TCP, PLAN 4.1/4.2): Hello -> Welcome, then pings,
//! keyframe requests and Bye. M2 wraps every message in Noise.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::time::Duration;

use annex_proto::control::{self, ByeReason, Message};
use annex_proto::{HEIGHT, PROTOCOL_VERSION, WIDTH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::Result;
use crate::clock::now_us;
use crate::pipeline::Pipeline;

const TIMEOUT: Duration = Duration::from_micros(control::TIMEOUT_US);

pub async fn refuse_busy(mut stream: TcpStream) {
    let _ = stream
        .write_all(
            &Message::Bye {
                reason: ByeReason::Busy,
            }
            .to_frame(),
        )
        .await;
}

async fn read_msg(r: &mut OwnedReadHalf) -> Result<Option<Message>> {
    let mut prefix = [0; 2];
    match r.read_exact(&mut prefix).await {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut body = vec![0; control::body_len(prefix)?];
    r.read_exact(&mut body).await?;
    Ok(Some(Message::decode_body(&body)?))
}

async fn send(w: &mut OwnedWriteHalf, m: Message) -> Result<()> {
    w.write_all(&m.to_frame()).await?;
    Ok(())
}

pub async fn run(stream: TcpStream, peer: SocketAddr) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut rd, mut wr) = stream.into_split();

    let hello = timeout(TIMEOUT, read_msg(&mut rd))
        .await
        .map_err(|_| "no Hello within 3 s")??;
    let Some(Message::Hello { version, udp_port }) = hello else {
        return Err(format!("expected Hello, got {hello:?}").into());
    };
    if version != PROTOCOL_VERSION {
        let _ = send(
            &mut wr,
            Message::Bye {
                reason: ByeReason::Version,
            },
        )
        .await;
        return Err(format!("viewer speaks protocol {version}, annexd {PROTOCOL_VERSION}").into());
    }

    let session = getrandom::u32()?;
    let dest = SocketAddr::new(peer.ip(), udp_port);
    let (failed_tx, mut failed_rx) = tokio::sync::mpsc::unbounded_channel();
    let pipeline =
        match tokio::task::spawn_blocking(move || Pipeline::start(session, dest, failed_tx)).await?
        {
            Ok(p) => p,
            Err(e) => {
                let _ = send(
                    &mut wr,
                    Message::Bye {
                        reason: ByeReason::Failed,
                    },
                )
                .await;
                return Err(e);
            }
        };
    info!(session = format_args!("{session:08x}"), %dest, "streaming");
    send(
        &mut wr,
        Message::Welcome {
            session,
            width: WIDTH,
            height: HEIGHT,
        },
    )
    .await?;

    let result: Result<()> = loop {
        tokio::select! {
            m = timeout(TIMEOUT, read_msg(&mut rd)) => match m {
                Err(_) => break Err("viewer silent for 3 s".into()),
                Ok(Err(e)) => break Err(e),
                Ok(Ok(None)) => break Ok(()),
                Ok(Ok(Some(msg))) => match msg {
                    Message::Ping { t_us } => {
                        if let Err(e) = send(&mut wr, Message::Pong { t_us, pc_us: now_us() }).await {
                            break Err(e);
                        }
                    }
                    Message::KeyframeRequest { last_good } => {
                        let sent = pipeline.request_keyframe(last_good);
                        debug!(?last_good, sent, "keyframe request");
                    }
                    Message::Bye { reason } => {
                        debug!(?reason, "viewer said bye");
                        break Ok(());
                    }
                    other => warn!("unexpected message from viewer: {other:?}"),
                },
            },
            Some(e) = failed_rx.recv() => {
                let _ = send(&mut wr, Message::Bye { reason: ByeReason::Failed }).await;
                break Err(e.into());
            }
        }
    };
    tokio::task::spawn_blocking(move || pipeline.stop()).await?;
    result
}
