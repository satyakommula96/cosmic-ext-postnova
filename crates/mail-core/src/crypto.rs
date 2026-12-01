//! Signing, encryption and their checks through GnuPG: `gpg` for OpenPGP
//! (PGP/MIME, RFC 3156) and `gpgsm` for S/MIME (RFC 8551). The user's own
//! keys, smartcards and passphrase prompt (gpg-agent's pinentry) are used;
//! nothing secret passes through this program.
//!
//! Every call runs a GnuPG process and waits for it: call from a blocking
//! context (`tokio::task::spawn_blocking`).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// OpenPGP or S/MIME.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scheme {
    #[default]
    Pgp,
    Smime,
}

impl Scheme {
    fn program(self) -> &'static str {
        match self {
            Self::Pgp => "gpg",
            Self::Smime => "gpgsm",
        }
    }
}

/// How an incoming message is protected (found when it is parsed; checked
/// or opened with [`Gpg`] when shown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protection {
    Signed(Scheme),
    Encrypted(Scheme),
    /// An OpenPGP block in plain text (`-----BEGIN PGP MESSAGE-----`).
    InlinePgp,
}

/// The result of checking a signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SigStatus {
    /// Valid, made by `signer`; `trusted` when the key is certified
    /// (fully or ultimately trusted in GnuPG).
    Good { signer: String, trusted: bool },
    /// The message was changed after signing, or the signature is forged.
    Bad { signer: String },
    /// Valid when made, but the key has expired or was revoked.
    Expired { signer: String },
    /// The signer's key is not in the keyring.
    NoKey { key: String },
    /// Could not be checked.
    Error(String),
}

/// A GnuPG installation (with its own home directory for tests).
#[derive(Debug, Clone, Default)]
pub struct Gpg {
    home: Option<PathBuf>,
}

impl Gpg {
    pub fn with_home(home: impl Into<PathBuf>) -> Self {
        Self {
            home: Some(home.into()),
        }
    }

    fn command(&self, scheme: Scheme) -> Command {
        let mut cmd = Command::new(scheme.program());
        if let Some(home) = &self.home {
            cmd.env("GNUPGHOME", home);
        }
        cmd.args(["--batch", "--no-tty", "--status-fd", "2"]);
        cmd
    }

    /// Runs GnuPG on `input`: (exit success, stdout, status lines).
    fn run(&self, scheme: Scheme, args: &[&str], input: &[u8]) -> Result<(bool, Vec<u8>, String)> {
        let mut child = self
            .command(scheme)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::Message(format!("{} is not available: {e}", scheme.program())))?;
        // Written from another thread: GnuPG may fill its output pipe
        // before reading all of its input.
        let mut stdin = child.stdin.take().expect("piped stdin");
        let input = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let output = child.wait_with_output()?;
        let _ = writer.join();
        let status = String::from_utf8_lossy(&output.stderr).into_owned();
        Ok((output.status.success(), output.stdout, status))
    }

    /// GnuPG is installed for `scheme`.
    pub fn available(&self, scheme: Scheme) -> bool {
        self.command(scheme)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// There is a secret key for `email` (so mail can be signed as it).
    pub fn has_secret_key(&self, scheme: Scheme, email: &str) -> bool {
        self.run(
            scheme,
            &["--with-colons", "--list-secret-keys", &format!("<{email}>")],
            b"",
        )
        .is_ok_and(|(ok, out, _)| ok && !out.is_empty())
    }

    /// The addresses among `emails` without a usable public key.
    pub fn missing_keys(&self, scheme: Scheme, emails: &[String]) -> Vec<String> {
        emails
            .iter()
            .filter(|email| {
                !self
                    .run(
                        scheme,
                        &["--with-colons", "--list-keys", &format!("<{email}>")],
                        b"",
                    )
                    .is_ok_and(|(ok, out, _)| ok && !out.is_empty())
            })
            .cloned()
            .collect()
    }

    /// A detached signature of `data` by `signer`: ASCII-armoured for PGP,
    /// DER for S/MIME.
    pub fn sign(&self, scheme: Scheme, data: &[u8], signer: &str) -> Result<Vec<u8>> {
        let user = format!("<{signer}>");
        let args: Vec<&str> = match scheme {
            Scheme::Pgp => vec![
                "--armor",
                "--detach-sign",
                "--digest-algo",
                "SHA256",
                "--local-user",
                &user,
            ],
            Scheme::Smime => vec!["--detach-sign", "--local-user", &user],
        };
        let (ok, out, status) = self.run(scheme, &args, data)?;
        if !ok || out.is_empty() {
            return Err(Error::Message(failure("signing failed", &status)));
        }
        Ok(out)
    }

    /// `data` encrypted for `recipients` (the sender among them, to read
    /// the sent copy), signed by `signer` too for PGP. Armoured for PGP,
    /// DER for S/MIME.
    pub fn encrypt(
        &self,
        scheme: Scheme,
        data: &[u8],
        recipients: &[String],
        signer: Option<&str>,
    ) -> Result<Vec<u8>> {
        let names: Vec<String> = recipients.iter().map(|r| format!("<{r}>")).collect();
        let user = signer.map(|s| format!("<{s}>"));
        let mut args: Vec<&str> = Vec::new();
        match scheme {
            Scheme::Pgp => {
                // Keys are taken as found in the keyring for the address,
                // as mail clients do; certifying them is GnuPG's business.
                args.extend(["--armor", "--encrypt", "--trust-model", "always"]);
                if let Some(user) = &user {
                    args.extend(["--sign", "--local-user", user]);
                }
            }
            Scheme::Smime => args.push("--encrypt"),
        }
        for name in &names {
            args.extend(["--recipient", name]);
        }
        let (ok, out, status) = self.run(scheme, &args, data)?;
        if !ok || out.is_empty() {
            return Err(Error::Message(failure("encryption failed", &status)));
        }
        Ok(out)
    }

    /// Checks a detached signature (`signature` armoured or DER) over `data`.
    pub fn verify(&self, scheme: Scheme, data: &[u8], signature: &[u8]) -> SigStatus {
        let mut file = match tempfile::NamedTempFile::new() {
            Ok(f) => f,
            Err(e) => return SigStatus::Error(e.to_string()),
        };
        if let Err(e) = file.write_all(signature).and_then(|()| file.flush()) {
            return SigStatus::Error(e.to_string());
        }
        let path = file.path().to_string_lossy().into_owned();
        match self.run(scheme, &["--verify", &path, "-"], data) {
            Ok((_, _, status)) => signature_status(&status)
                .unwrap_or_else(|| SigStatus::Error(failure("no signature found", &status))),
            Err(e) => SigStatus::Error(e.to_string()),
        }
    }

    /// Checks an S/MIME signature that wraps its content (`signed-data`),
    /// returning the content.
    pub fn verify_opaque(&self, scheme: Scheme, data: &[u8]) -> Result<(Vec<u8>, SigStatus)> {
        let (_, out, status) = self.run(scheme, &["--verify", "--output", "-"], data)?;
        let sig = signature_status(&status)
            .unwrap_or_else(|| SigStatus::Error(failure("no signature found", &status)));
        Ok((out, sig))
    }

    /// Decrypts `data` (armoured or DER). Returns the plaintext and, when it
    /// was signed inside (PGP), the signature's status.
    pub fn decrypt(&self, scheme: Scheme, data: &[u8]) -> Result<(Vec<u8>, Option<SigStatus>)> {
        let (ok, out, status) = self.run(scheme, &["--decrypt"], data)?;
        if !ok || out.is_empty() {
            let reason = if status.contains("NO_SECKEY") {
                "no secret key can open it".to_owned()
            } else {
                failure("decryption failed", &status)
            };
            return Err(Error::Message(reason));
        }
        Ok((out, signature_status(&status)))
    }
}

/// A protected message opened: its readable body, whether it was
/// encrypted, and its signature's status when signed.
#[derive(Debug, Clone)]
pub struct Unlocked {
    pub body: crate::models::MessageBody,
    pub encrypted: bool,
    pub signature: Option<SigStatus>,
}

/// Checks the signature of and/or decrypts the raw message `raw` (shown as
/// message `id`). Encrypted messages may ask for the passphrase.
pub fn unlock(gpg: &Gpg, id: crate::models::MessageId, raw: &[u8]) -> Result<Unlocked> {
    unlock_depth(gpg, id, raw, 0)
}

fn unlock_depth(
    gpg: &Gpg,
    id: crate::models::MessageId,
    raw: &[u8],
    depth: usize,
) -> Result<Unlocked> {
    use mail_parser::{MessageParser, PartType};
    let body = crate::parse::body(id, raw);
    let Some(protection) = body.protection else {
        return Ok(Unlocked {
            body,
            encrypted: false,
            signature: None,
        });
    };
    if depth > 3 {
        return Err(Error::Message("too many layers of protection".into()));
    }
    let m = MessageParser::default()
        .parse(raw)
        .ok_or(Error::Message("unreadable message".into()))?;
    let children = |i: usize| -> Vec<usize> {
        match m.parts.get(i).map(|p| &p.body) {
            Some(PartType::Multipart(ids)) => ids.iter().map(|&c| c as usize).collect(),
            _ => Vec::new(),
        }
    };
    // Opened content may be protected again (signed, then encrypted).
    let inner = |plain: &[u8], encrypted: bool, signature: Option<SigStatus>| {
        let mut opened = unlock_depth(gpg, id, plain, depth + 1)?;
        opened.encrypted |= encrypted;
        opened.signature = opened.signature.or(signature);
        Ok(opened)
    };
    match protection {
        Protection::Signed(scheme) => {
            let kids = children(0);
            let (Some(&content), Some(&sig)) = (kids.first(), kids.get(1)) else {
                // S/MIME opaque signing: the content is inside the signature.
                let (plain, status) = gpg.verify_opaque(scheme, m.parts[0].contents())?;
                return inner(&plain, false, Some(status));
            };
            let part = &m.parts[content];
            let signed = raw
                .get(part.offset_header as usize..part.offset_end as usize)
                .unwrap_or_default();
            let signature = m.parts[sig].contents();
            // The line break before the next boundary is not signed.
            let trimmed = signed.strip_suffix(b"\r\n").unwrap_or(signed);
            let mut status = gpg.verify(scheme, trimmed, signature);
            if matches!(status, SigStatus::Bad { .. }) && trimmed.len() != signed.len() {
                status = gpg.verify(scheme, signed, signature);
            }
            Ok(Unlocked {
                body,
                encrypted: false,
                signature: Some(status),
            })
        }
        Protection::Encrypted(Scheme::Pgp) => {
            let kids = children(0);
            let sealed = kids
                .get(1)
                .map(|&i| m.parts[i].contents())
                .ok_or(Error::Message("the encrypted part is missing".into()))?;
            let (plain, signature) = gpg.decrypt(Scheme::Pgp, sealed)?;
            inner(&plain, true, signature)
        }
        Protection::Encrypted(Scheme::Smime) => {
            let (plain, signature) = gpg.decrypt(Scheme::Smime, m.parts[0].contents())?;
            inner(&plain, true, signature)
        }
        Protection::InlinePgp => {
            let text = body.text.clone();
            let start = text
                .find("-----BEGIN PGP MESSAGE-----")
                .ok_or(Error::Message("no PGP block".into()))?;
            let end = text[start..]
                .find("-----END PGP MESSAGE-----")
                .map(|e| start + e + "-----END PGP MESSAGE-----".len())
                .ok_or(Error::Message("the PGP block is cut off".into()))?;
            let (plain, signature) = gpg.decrypt(Scheme::Pgp, &text.as_bytes()[start..end])?;
            let mut body = body;
            body.text = format!(
                "{}{}{}",
                &text[..start],
                String::from_utf8_lossy(&plain),
                &text[end..]
            );
            body.html = None;
            body.protection = None;
            Ok(Unlocked {
                body,
                encrypted: true,
                signature,
            })
        }
    }
}

/// A short reason from GnuPG's status output.
fn failure(what: &str, status: &str) -> String {
    let detail = status
        .lines()
        .rev()
        .find(|l| !l.starts_with("[GNUPG:]") && !l.trim().is_empty())
        .map(|l| l.trim_start_matches("gpg: ").trim_start_matches("gpgsm: "));
    match detail {
        Some(d) => format!("{what}: {d}"),
        None => what.to_owned(),
    }
}

/// The signature outcome in GnuPG's status lines, if there was one.
fn signature_status(status: &str) -> Option<SigStatus> {
    let lines: Vec<Vec<&str>> = status
        .lines()
        .filter_map(|l| l.strip_prefix("[GNUPG:] "))
        .map(|l| l.splitn(3, ' ').collect())
        .collect();
    let signer = |l: &Vec<&str>| l.get(2).map(|s| (*s).to_owned()).unwrap_or_default();
    let trusted = lines
        .iter()
        .any(|l| matches!(l[0], "TRUST_FULLY" | "TRUST_ULTIMATE"));
    for l in &lines {
        match l[0] {
            "BADSIG" => return Some(SigStatus::Bad { signer: signer(l) }),
            "EXPKEYSIG" | "REVKEYSIG" | "EXPSIG" => {
                return Some(SigStatus::Expired { signer: signer(l) });
            }
            _ => {}
        }
    }
    for l in &lines {
        match l[0] {
            "GOODSIG" => {
                return Some(SigStatus::Good {
                    signer: signer(l),
                    trusted,
                });
            }
            "ERRSIG" => {
                let key = l.get(1).map(|s| (*s).to_owned()).unwrap_or_default();
                // ERRSIG <key> <algo> <hash> <class> <time> <rc> [<fpr>];
                // rc 9: no public key.
                let rc = l.get(2).and_then(|rest| rest.split(' ').nth(4));
                return Some(if rc == Some("9") {
                    SigStatus::NoKey { key }
                } else {
                    SigStatus::Error(format!("the signature could not be checked ({key})"))
                });
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A throwaway keyring with a signing and encryption key for
    /// `ada@example.org` (no passphrase), or `None` without gpg.
    pub(crate) fn test_keyring() -> Option<(tempfile::TempDir, Gpg)> {
        let dir = tempfile::tempdir().ok()?;
        let gpg = Gpg::with_home(dir.path());
        if !gpg.available(Scheme::Pgp) {
            eprintln!("gpg not installed; skipping");
            return None;
        }
        let made = gpg
            .run(
                Scheme::Pgp,
                &[
                    "--passphrase",
                    "",
                    "--quick-gen-key",
                    "Ada <ada@example.org>",
                    "ed25519",
                    "sign,cert",
                    "never",
                ],
                b"",
            )
            .ok()?;
        assert!(made.0, "test key: {}", made.2);
        let fpr = gpg
            .run(
                Scheme::Pgp,
                &["--with-colons", "--list-keys", "ada@example.org"],
                b"",
            )
            .ok()?
            .1;
        let fpr = String::from_utf8_lossy(&fpr).lines().find_map(|l| {
            l.strip_prefix("fpr:")
                .map(|r| r.trim_matches(':').to_owned())
        })?;
        let sub = gpg
            .run(
                Scheme::Pgp,
                &[
                    "--passphrase",
                    "",
                    "--quick-add-key",
                    &fpr,
                    "cv25519",
                    "encr",
                    "never",
                ],
                b"",
            )
            .ok()?;
        assert!(sub.0, "test subkey: {}", sub.2);
        Some((dir, gpg))
    }

    #[test]
    fn sign_verify_encrypt_decrypt() {
        let Some((_dir, gpg)) = test_keyring() else {
            return;
        };
        assert!(gpg.has_secret_key(Scheme::Pgp, "ada@example.org"));
        assert_eq!(
            gpg.missing_keys(
                Scheme::Pgp,
                &["ada@example.org".into(), "bob@example.org".into()]
            ),
            ["bob@example.org"]
        );
        let data = b"Hello\r\n";
        let sig = gpg.sign(Scheme::Pgp, data, "ada@example.org").unwrap();
        assert!(matches!(
            gpg.verify(Scheme::Pgp, data, &sig),
            SigStatus::Good { signer, .. } if signer.contains("ada@example.org")
        ));
        assert!(matches!(
            gpg.verify(Scheme::Pgp, b"Hellp\r\n", &sig),
            SigStatus::Bad { .. }
        ));
        let sealed = gpg
            .encrypt(
                Scheme::Pgp,
                data,
                &["ada@example.org".into()],
                Some("ada@example.org"),
            )
            .unwrap();
        assert!(sealed.starts_with(b"-----BEGIN PGP MESSAGE-----"));
        let (plain, signature) = gpg.decrypt(Scheme::Pgp, &sealed).unwrap();
        assert_eq!(plain, data);
        assert!(matches!(signature, Some(SigStatus::Good { .. })));
        assert!(
            gpg.encrypt(Scheme::Pgp, data, &["bob@example.org".into()], None)
                .is_err()
        );
    }

    fn letter(sign: bool, encrypt: bool) -> crate::models::Outgoing {
        crate::models::Outgoing {
            to: vec![crate::models::Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            subject: "Secret plans".into(),
            text: "Meet at noon. Grüße!".into(),
            html: Some("<p>Meet at <b>noon</b>. Grüße!</p>".into()),
            attachments: vec![crate::models::OutgoingAttachment {
                name: "plan.txt".into(),
                mime_type: "text/plain".into(),
                data: std::sync::Arc::new(b"step 1\nstep 2\n".to_vec()),
            }],
            sign,
            encrypt,
            ..Default::default()
        }
    }

    #[test]
    fn signed_and_encrypted_mail_round_trips() {
        let Some((_dir, gpg)) = test_keyring() else {
            return;
        };
        let account = crate::config::guess_config("Ada", "ada@example.org");
        let raw = |out| {
            crate::smtp::build_with(&account, &out, &gpg)
                .unwrap()
                .formatted()
        };

        // Signed: readable as is, and the signature checks out.
        let signed = raw(letter(true, false));
        let opened = unlock(&gpg, 1, &signed).unwrap();
        assert!(!opened.encrypted);
        assert!(
            matches!(&opened.signature, Some(SigStatus::Good { signer, .. }) if signer.contains("ada@")),
            "{:?}",
            opened.signature
        );
        assert!(opened.body.text.contains("Meet at noon"));
        let names: Vec<&str> = opened
            .body
            .attachments
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["plan.txt"], "the signature is not listed as a file");

        // Changed in transit: the signature fails.
        let tampered = String::from_utf8_lossy(&signed).replace("noon", "dawn");
        let opened = unlock(&gpg, 1, tampered.as_bytes()).unwrap();
        assert!(
            matches!(opened.signature, Some(SigStatus::Bad { .. })),
            "{:?}",
            opened.signature
        );

        // Signed and encrypted: nothing readable on the wire.
        let sealed = raw(letter(true, true));
        let text = String::from_utf8_lossy(&sealed);
        assert!(text.contains("multipart/encrypted"));
        assert!(!text.contains("noon") && !text.contains("plan.txt"));
        let opened = unlock(&gpg, 1, &sealed).unwrap();
        assert!(opened.encrypted);
        assert!(
            matches!(opened.signature, Some(SigStatus::Good { .. })),
            "{:?}",
            opened.signature
        );
        assert!(opened.body.text.contains("Meet at noon. Grüße!"));
        assert!(
            opened
                .body
                .html
                .as_deref()
                .is_some_and(|h| h.contains("<b>noon</b>"))
        );
        assert_eq!(opened.body.attachments.len(), 1);

        // A recipient without a key: refused before anything is sent.
        let mut out = letter(false, true);
        out.to[0].email = "bob@example.org".into();
        let err = crate::smtp::build_with(&account, &out, &gpg).unwrap_err();
        assert!(err.to_string().contains("bob@example.org"), "{err}");

        // Drafts stay as written.
        let draft = crate::smtp::build_draft(&account, &letter(true, true), "d@x").unwrap();
        assert!(String::from_utf8_lossy(&draft.formatted()).contains("Meet at noon"));
    }

    #[test]
    fn status_lines() {
        assert_eq!(
            signature_status("[GNUPG:] ERRSIG ABCDEF 22 8 00 1700000000 9 -\n"),
            Some(SigStatus::NoKey {
                key: "ABCDEF".into()
            })
        );
        assert_eq!(
            signature_status("[GNUPG:] GOODSIG ABC Ada <a@x>\n[GNUPG:] TRUST_ULTIMATE 0 pgp\n"),
            Some(SigStatus::Good {
                signer: "Ada <a@x>".into(),
                trusted: true
            })
        );
        assert_eq!(signature_status("gpg: nothing\n"), None);
    }
}
