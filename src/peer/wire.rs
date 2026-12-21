//! Bounded, canonical, domain-separated messages for a single pair. Only
//! commitments travel. The sender retains the exact original offer locally.
use super::{identity, Request};
use crate::mount::offline::receipt::{Published, Snapshot};
use anyhow::{anyhow, ensure, Result};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use ed25519_dalek::VerifyingKey;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

const OFFER: &str = "rpo1_";
const ACK: &str = "rpa1_";
pub(super) const MAX_MESSAGE: usize = 4096;
const LIFETIME: u64 = 3600;
const SKEW: u64 = 120;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    payload: T,
    signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Offer {
    nonce: String,
    issued: u64,
    sender: String,
    receiver: String,
    source: String,
    generation: u64,
    tree: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledgement {
    request: String,
    observed: u64,
    destination: String,
    generation: u64,
    tree: String,
    file_bodies_verified: bool,
}

fn hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn check_peer(local: &str, peer: &str) -> Result<()> {
    ensure!(hex(local) && hex(peer) && local != peer, "two independent identities required");
    let bytes: [u8; 32] = HEXLOWER.decode(peer.as_bytes())?.try_into().map_err(|_| anyhow!("public key length"))?;
    let key = VerifyingKey::from_bytes(&bytes).map_err(|_| anyhow!("invalid peer key"))?;
    ensure!(!key.is_weak(), "invalid peer key");
    Ok(())
}

fn frame<T: Serialize>(kind: &str, data: &T) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&("RPool peer metadata observation v1", kind, data))?)
}

fn seal<T: Serialize>(r: &Request, local: &str, kind: &str, payload: T) -> Result<String> {
    let (key, signature) = identity::sign(&r.key_file, &frame(kind, &payload)?)?;
    ensure!(key == local, "key changed while signing");
    let bytes = serde_json::to_vec(&Envelope { payload, signature })?;
    let token = format!("{kind}{}", BASE64URL_NOPAD.encode(&bytes));
    ensure!(token.len() <= MAX_MESSAGE, "message size");
    Ok(token)
}

fn open<T: DeserializeOwned + Serialize>(token: &str, kind: &str, pinned: &str) -> Result<T> {
    ensure!(token.len() <= MAX_MESSAGE, "message size");
    let encoded = token.strip_prefix(kind).ok_or_else(|| anyhow!("message kind"))?;
    let bytes = BASE64URL_NOPAD.decode(encoded.as_bytes())?;
    ensure!(BASE64URL_NOPAD.encode(&bytes) == encoded, "non-canonical encoding");
    let envelope: Envelope<T> = serde_json::from_slice(&bytes)?;
    ensure!(serde_json::to_vec(&envelope)? == bytes, "non-canonical message");
    identity::verify(pinned, &frame(kind, &envelope.payload)?, &envelope.signature)?;
    Ok(envelope.payload)
}

fn commitment<T: Serialize>(tag: &str, value: &T) -> Result<String> {
    Ok(blake3::hash(&frame(tag, value)?).to_hex().to_string())
}

fn tree(nonce: &str, r: &Request, snapshot: &Snapshot) -> Result<String> {
    tree_commitment(nonce, (&r.pool, &r.folder, r.absent.as_deref()),
        (&snapshot.scope, &snapshot.digest, snapshot.files, snapshot.folders))
}

/// Local and online views use the same selection and tree domain. A cloud
/// view deliberately has no workspace device/generation and cannot sign an ACK.
fn tree_commitment(nonce: &str, (pool, folder, absent): (&str, &str, Option<&str>),
                   (scope, digest, files, folders): (&str, &str, u64, u64)) -> Result<String> {
    commitment("tree", &(nonce, scope, pool, folder, absent, digest, files, folders))
}

fn device(nonce: &str, snapshot: &Snapshot) -> Result<String> {
    commitment("workspace", &(nonce, &snapshot.device))
}

pub(super) fn issue(r: &Request, local: &str, snapshot: &Snapshot, now: u64) -> Result<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow!("random source unavailable"))?;
    let nonce = HEXLOWER.encode(&random);
    let offer = Offer {
        source: device(&nonce, snapshot)?,
        tree: tree(&nonce, r, snapshot)?,
        generation: snapshot.generation,
        nonce,
        issued: now,
        sender: local.to_owned(),
        receiver: r.peer_key.clone(),
    };
    seal(r, local, OFFER, offer)
}

pub(super) fn open_offer(token: &str, sender: &str, receiver: &str, now: u64) -> Result<Offer> {
    let request: Offer = open(token, OFFER, sender)?;
    ensure!(request.sender == sender && request.receiver == receiver && hex(&request.nonce)
        && hex(&request.tree) && hex(&request.source), "different pair or selection");
    request.current(now)?;
    Ok(request)
}

impl Offer {
    pub(super) fn match_published(&self, r: &super::FolderRequest, view: &Published, now: u64) -> Result<u64> {
        self.current(now)?;
        let actual = tree_commitment(&self.nonce, (&r.pool, &r.folder, r.absent.as_deref()),
            (&view.scope, &view.digest, view.files, view.folders))?;
        ensure!(self.tree == actual, "published tree differs from signed selection");
        self.issued.checked_add(LIFETIME).ok_or_else(|| anyhow!("invalid expiry"))
    }

    fn current(&self, now: u64) -> Result<()> {
        ensure!(self.issued > 0 && self.issued <= now.saturating_add(SKEW)
            && now < self.issued.saturating_add(LIFETIME), "expired offer or clock changed");
        Ok(())
    }

    pub(super) fn acknowledge(&self, r: &Request, local: &str, snapshot: &Snapshot, now: u64) -> Result<String> {
        self.current(now)?;
        let destination = device(&self.nonce, snapshot)?;
        ensure!(destination != self.source && self.tree == tree(&self.nonce, r, snapshot)?, "not an independent matching tree");
        seal(r, local, ACK, Acknowledgement {
            request: commitment("challenge", &r.offer)?,
            observed: now,
            destination,
            generation: snapshot.generation,
            tree: self.tree.clone(),
            file_bodies_verified: false,
        })
    }

    pub(super) fn verify(&self, r: &Request, snapshot: &Snapshot, now: u64) -> Result<u64> {
        self.current(now)?;
        ensure!(now >= self.issued && self.source == device(&self.nonce, snapshot)?
            && self.generation == snapshot.generation && self.tree == tree(&self.nonce, r, snapshot)?,
            "source changed since challenge");
        let ack: Acknowledgement = open(&r.receipt, ACK, &r.peer_key)?;
        ensure!(ack.request == commitment("challenge", &r.offer)? && ack.tree == self.tree
            && hex(&ack.destination) && ack.destination != self.source && !ack.file_bodies_verified,
            "unrelated receipt");
        self.current(ack.observed)?;
        ensure!(ack.observed > 0 && ack.observed <= now.saturating_add(SKEW), "remote clock changed");
        Ok(ack.observed)
    }
}
