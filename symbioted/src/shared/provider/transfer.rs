//! A single in-flight transfer on an enrolled provider WebSocket. The
//! existing message cap applies independently to every binary fragment.
use super::*;
use std::sync::Arc;

#[cfg(feature = "remote-provider")]
use crate::images::MAX_IMAGE;
const CHUNK: usize = 32 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ChannelKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<Uuid>,
    pub session: Uuid,
    pub access: Access,
    pub profile: String,
    pub revision: String,
}

impl From<&Inference> for ChannelKey {
    fn from(r: &Inference) -> Self {
        Self {
            turn: r.turn,
            session: r.session,
            access: r.access.clone(),
            profile: r.profile.clone(),
            revision: r.revision.clone(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ImageRef {
    pub bytes: usize,
    pub hash: String,
}

#[derive(Clone)]
pub(super) struct Attachment {
    pub meta: ImageRef,
    pub data: Arc<[u8]>,
}

impl Attachment {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut reader = crate::images::reader(bytes)?;
        // Decode through the final row, checking the compressed data and CRCs
        // without allocating the full raster.
        while reader.next_row()?.is_some() {}
        reader.finish()?;
        Ok(Self {
            meta: ImageRef {
                bytes: bytes.len(),
                hash: digest(bytes),
            },
            data: bytes.into(),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Patch {
    base: Option<String>,
    prefix: usize,
    compressed: bool,
    hash: String,
}

#[cfg(feature = "gateway")]
impl Patch {
    pub fn encode(
        context: &[u8],
        previous: &[u8],
        version: Option<String>,
        compact: bool,
    ) -> Result<(Self, Vec<u8>)> {
        ensure!(context.len() < MAX_FRAME, "context too large");
        let prefix =
            if compact && !previous.is_empty() && version.as_ref() == Some(&digest(previous)) {
                context
                    .iter()
                    .zip(previous)
                    .take_while(|(a, b)| a == b)
                    .count()
            } else {
                0
            };
        let tail = &context[prefix..];
        let mut data = tail.to_vec();
        if compact && tail.len() >= 128 {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(tail)?;
            let packed = encoder.finish()?;
            if packed.len() < data.len() {
                data = packed;
            }
        }
        Ok((
            Self {
                base: version.filter(|_| prefix > 0),
                prefix,
                compressed: data.len() < tail.len(),
                hash: digest(context),
            },
            data,
        ))
    }
}

#[cfg(feature = "remote-provider")]
impl Patch {
    fn decode(&self, previous: &[u8], bytes: &[u8], compact: bool) -> Result<Vec<u8>> {
        ensure!(
            compact || (!self.compressed && self.prefix == 0),
            "unsupported encoding"
        );
        ensure!(
            (self.prefix == 0 && self.base.is_none())
                || (self.prefix > 0 && self.base.as_ref() == Some(&digest(previous))),
            "wrong base"
        );
        let mut data = previous
            .get(..self.prefix)
            .context("invalid prefix")?
            .to_vec();
        ensure!(
            bytes.len() < MAX_FRAME && data.len() < MAX_FRAME,
            "oversize context"
        );
        if self.compressed {
            let mut decoder = flate2::Decompress::new(true);
            data.resize(MAX_FRAME, 0);
            let status = decoder.decompress(
                bytes,
                &mut data[self.prefix..],
                flate2::FlushDecompress::Finish,
            )?;
            ensure!(
                status == flate2::Status::StreamEnd && decoder.total_in() == bytes.len() as u64,
                "incomplete context"
            );
            data.truncate(self.prefix + decoder.total_out() as usize);
        } else {
            ensure!(bytes.len() < MAX_FRAME - data.len(), "context too large");
            data.extend_from_slice(bytes);
        }
        ensure!(
            data.len() < MAX_FRAME && digest(&data) == self.hash,
            "context mismatch"
        );
        Ok(data)
    }
}

#[cfg(feature = "gateway")]
pub(super) async fn upload<S: AsyncRead + AsyncWrite + Unpin>(
    channel: &mut hub::Channel<'_, S, Frame>,
    id: Uuid,
    request: &Inference,
    previous: Option<&[u8]>,
    image: Option<&Attachment>,
    mut check: impl FnMut(Option<Frame>) -> Result<()>,
) -> Result<Vec<u8>> {
    channel
        .send(&Frame::Prepare {
            id,
            target: request.into(),
            deadline_ms: request.deadline_ms,
            image: image.map(|v| v.meta.clone()),
        })
        .await?;
    let (version, cached) = loop {
        match channel.receive().await? {
            Frame::Beat {} => continue,
            Frame::Ready {
                id: ack,
                version,
                cached,
            } if ack == id => break (version, cached),
            frame => check(Some(frame))?,
        }
    };
    let context = serde_json::to_vec(&request.context)?;
    ensure!(
        !cached || (previous.is_some() && image.is_some()),
        "unexpected cache response"
    );
    let (patch, data) = Patch::encode(
        &context,
        previous.unwrap_or_default(),
        version,
        previous.is_some(),
    )?;
    check(None)?;
    channel.send(&Frame::Payload { id, patch }).await?;
    channel.send_binary(&data).await?;
    if let Some(image) = image.filter(|_| !cached) {
        for chunk in image.data.chunks(CHUNK) {
            check(None)?;
            channel.send_binary(chunk).await?;
        }
    }
    Ok(context)
}

#[cfg(feature = "remote-provider")]
pub(super) struct Snapshot {
    target: ChannelKey,
    context: Vec<u8>,
    image: Option<Attachment>,
    expires: Instant,
}

#[cfg(feature = "remote-provider")]
impl Snapshot {
    pub fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }

    fn matches(&self, key: &ChannelKey) -> bool {
        !self.expired() && &self.target == key
    }
}

#[cfg(feature = "remote-provider")]
async fn binary<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) -> Result<Vec<u8>> {
    let Message::Binary(data) = ws.next().await.context("incomplete transfer")?? else {
        bail!("expected binary data")
    };
    Ok(data.to_vec())
}

#[cfg(feature = "remote-provider")]
pub(super) struct Download {
    pub id: Uuid,
    pub target: ChannelKey,
    pub deadline_ms: u64,
    pub image: Option<ImageRef>,
}

#[cfg(feature = "remote-provider")]
impl Download {
    pub async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
        self,
        ws: &mut WebSocketStream<S>,
        cache: &mut Option<Snapshot>,
        compact: bool,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<(Inference, Option<Attachment>)> {
        let Self {
            id,
            target,
            deadline_ms,
            image,
        } = self;
        ensure!(
            !id.is_nil() && !target.session.is_nil() && deadline_ms > now(),
            "invalid transfer"
        );
        if let Some(meta) = &image {
            ensure!(
                (1..=MAX_IMAGE).contains(&meta.bytes) && meta.hash.len() == 64,
                "invalid attachment"
            );
        }
        // Per-link storage implicitly binds the issuer and the authenticated
        // enrollment. Never report a cache hit outside the full scope.
        let prior = cache.take().filter(|s| compact && s.matches(&target));
        let version = prior.as_ref().map(|s| digest(&s.context));
        let mut hit = prior
            .as_ref()
            .and_then(|s| s.image.as_ref())
            .filter(|a| Some(&a.meta) == image.as_ref())
            .cloned();
        send(
            ws,
            &Frame::Ready {
                id,
                version,
                cached: hit.is_some(),
            },
        )
        .await?;
        let Frame::Payload { id: sent, patch } = receive(ws).await? else {
            bail!("expected patch")
        };
        ensure!(sent == id, "wrong transfer");
        let bytes = patch.decode(
            prior.as_ref().map_or(&[], |s| s.context.as_slice()),
            &binary(ws).await?,
            compact,
        )?;
        let context = serde_json::from_slice(&bytes)?;
        if let Some(meta) = image.filter(|_| hit.is_none()) {
            let mut data = Vec::with_capacity(meta.bytes);
            while data.len() < meta.bytes {
                let chunk = binary(ws).await?;
                check()?;
                ensure!(
                    chunk.len() == CHUNK.min(meta.bytes - data.len()),
                    "invalid fragment"
                );
                data.extend_from_slice(&chunk);
            }
            let decoded = tokio::task::spawn_blocking(move || Attachment::parse(&data)).await??;
            ensure!(decoded.meta == meta, "wrong attachment");
            hit = Some(decoded);
        }
        ensure!(
            matches!(receive(ws).await?, Frame::Dispatch{id: sent} if sent == id),
            "missing dispatch"
        );
        check()?;
        ensure!(deadline_ms > now(), "expired transfer");
        if compact {
            *cache = Some(Snapshot {
                target: target.clone(),
                context: bytes,
                image: hit.clone(),
                expires: Instant::now() + Duration::from_secs(60),
            });
        }
        Ok((
            Inference {
                turn: target.turn,
                session: target.session,
                access: target.access,
                profile: target.profile,
                revision: target.revision,
                deadline_ms,
                context,
            },
            hit,
        ))
    }
}

#[cfg(all(test, feature = "gateway", feature = "remote-provider"))]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[test]
    fn only_acknowledged_exact_context_can_be_reused() -> Result<()> {
        let base = "こんにちは".repeat(500).into_bytes();
        let next = [base.as_slice(), b"new observation"].concat();
        let (delta, bytes) = Patch::encode(&next, &base, Some(digest(&base)), true)?;
        assert_eq!(bytes, b"new observation");
        assert_eq!(delta.decode(&base, &bytes, true)?, next);
        assert!(delta.decode(b"stale", &bytes, true).is_err());
        assert!(delta.decode(&base, b"wrong", true).is_err());
        assert!(delta.decode(&base, &bytes, false).is_err());
        // A missing or stale acknowledgment uses one complete transfer.
        for ack in [None, Some(digest("stale"))] {
            let (full, mut bytes) = Patch::encode(&next, &base, ack, true)?;
            assert!(full.compressed && full.base.is_none() && full.prefix == 0);
            assert_eq!(full.decode(&[], &bytes, true)?, next);
            assert!(full.decode(&[], &bytes, false).is_err());
            assert!(full.decode(&[], &bytes[..bytes.len() - 1], true).is_err());
            bytes.push(0);
            assert!(full.decode(&[], &bytes, true).is_err());
        }
        let (raw, bytes) = Patch::encode(&next, &base, Some(digest(&base)), false)?;
        assert_eq!(bytes, raw.decode(&[], &next, false)?);
        assert!(Patch::encode(&vec![0; MAX_FRAME], &[], None, true).is_err());
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![0; MAX_FRAME * 4])?;
        let oversized = Patch {
            compressed: true,
            hash: digest(vec![0; MAX_FRAME]),
            ..raw
        };
        assert!(oversized.decode(&[], &encoder.finish()?, true).is_err());
        Ok(())
    }

    fn request() -> Result<Inference> {
        Ok(serde_json::from_value(serde_json::json!({
            "session":Uuid::new_v4(), "access":{"account":Uuid::new_v4(),"segment":"lab"},
            "profile":"chat","revision":digest("issuer and destination"),"deadline_ms":now()+5000,
            "context":{"instruction":"answer","user":"hi","reply_tokens":32,"tools":[],"observations":[]}
        }))?)
    }

    fn image() -> Result<Attachment> {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 256, 128);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::NoCompression);
        encoder
            .write_header()?
            .write_image_data(&vec![18; 256 * 128 * 3])?;
        assert!(png.len() > MAX_FRAME);
        Attachment::parse(&png)
    }

    #[tokio::test]
    async fn cold_warm_missing_expired_evicted_and_isolated() -> Result<()> {
        let mut request = request()?;
        let mut cache: Option<Snapshot> = None;
        let image = image()?;
        let mut previous = Vec::new();
        let mut fragments = 0;
        let first = request.access.clone();
        for case in [
            "cold", "warm", "missing", "expire", "other", "evicted", "segment", "profile",
            "revision", "session",
        ] {
            match case {
                "missing" => cache.as_mut().unwrap().image = None,
                "expire" => cache.as_mut().unwrap().expires = Instant::now(),
                "other" => request.access.account = Uuid::new_v4(),
                "evicted" => request.access = first.clone(),
                "segment" => request.access.segment = "second".into(),
                "profile" => request.profile = "alternate".into(),
                "revision" => request.revision = digest("new destination"),
                "session" => request.session = Uuid::new_v4(),
                _ => (),
            }
            request.context.user.push('!');
            let before = fragments;
            let (a, b) = tokio::io::duplex(4096);
            let mut channel = hub::Channel {
                ws: WebSocketStream::from_raw_socket(a, Role::Server, ws_limits()).await,
                traffic: None,
                is_control: |_| false,
            };
            let mut peer = WebSocketStream::from_raw_socket(b, Role::Client, ws_limits()).await;
            let id = Uuid::new_v4();
            let sender = async {
                let data = upload(
                    &mut channel,
                    id,
                    &request,
                    Some(&previous),
                    Some(&image),
                    |_| Ok(()),
                )
                .await?;
                channel.send(&Frame::Dispatch { id }).await?;
                Ok::<_, anyhow::Error>(data)
            };
            let receiver = async {
                let Frame::Prepare {
                    id,
                    target,
                    deadline_ms,
                    image,
                } = receive(&mut peer).await?
                else {
                    bail!("no prepare")
                };
                Download {
                    id,
                    target,
                    deadline_ms,
                    image,
                }
                .receive(&mut peer, &mut cache, true, || {
                    fragments += 1;
                    Ok(())
                })
                .await
            };
            let (sent, (rebuilt, attachment)) = tokio::try_join!(sender, receiver)?;
            assert_eq!(serde_json::to_vec(&request)?, serde_json::to_vec(&rebuilt)?);
            assert_eq!(attachment.unwrap().data, image.data);
            // One final permission check plus one check per uploaded fragment.
            assert_eq!(
                fragments - before,
                if case == "warm" {
                    1
                } else {
                    1 + image.data.len().div_ceil(CHUNK)
                },
                "{case}"
            );
            previous = sent;
        }
        Ok(())
    }

    #[tokio::test]
    async fn interruption_revocation_or_wrong_image_cannot_commit() -> Result<()> {
        let request = request()?;
        let image = image()?;
        let bytes = serde_json::to_vec(&request.context)?;
        for case in ["missing", "interrupted", "wrong", "revoked", "cancel"] {
            let id = Uuid::new_v4();
            let mut cache = None;
            let (a, b) = tokio::io::duplex(4 * MAX_FRAME);
            let mut host = WebSocketStream::from_raw_socket(a, Role::Server, ws_limits()).await;
            let mut peer = WebSocketStream::from_raw_socket(b, Role::Client, ws_limits()).await;
            let mut meta = image.meta.clone();
            if case == "wrong" {
                meta.hash = digest("other");
            }
            let download = Download {
                id,
                target: (&request).into(),
                deadline_ms: request.deadline_ms,
                image: Some(meta),
            };
            let (patch, data) = Patch::encode(&bytes, &[], None, true)?;
            send(&mut host, &Frame::Payload { id, patch }).await?;
            host.send(Message::Binary(data.into())).await?;
            for chunk in image.data.chunks(CHUNK) {
                if case == "missing" {
                    break;
                }
                host.send(Message::Binary(chunk.to_vec().into())).await?;
                if case == "interrupted" {
                    break;
                }
            }
            if case == "cancel" {
                send(&mut host, &Frame::Cancel { id }).await?;
            } else if case == "interrupted" {
                host.close(None).await?;
            } else {
                send(&mut host, &Frame::Dispatch { id }).await?;
            }
            let received = download
                .receive(&mut peer, &mut cache, true, || {
                    ensure!(case != "revoked", "revoked");
                    Ok(())
                })
                .await;
            assert!(received.is_err() && cache.is_none(), "{case}");
        }
        Ok(())
    }
}
