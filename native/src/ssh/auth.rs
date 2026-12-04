//! Signing in to one hop: a private key (with its OpenSSH certificate when
//! the host trusts a user CA) or a password, then whatever the host goes on
//! to ask in keyboard-interactive rounds, such as a one-time code. A stored
//! password answers one question, a lone hidden one that does not read as a
//! request for a code, as a PAM password prompt is; every other question
//! goes to the user through a [`Prompter`].

use super::{Clock, Hop, Verifier};
use crate::{Error, Result};
use russh::{
    MethodKind,
    client::{AuthResult, Handle, KeyboardInteractiveAuthResponse},
    keys::{Certificate, PrivateKeyWithHashAlg, decode_secret_key},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

pub enum Credential {
    Key {
        /// OpenSSH private key text, already decrypted.
        private: Zeroizing<String>,
        /// An OpenSSH certificate for that key (`*-cert.pub`).
        certificate: Option<String>,
    },
    Password(Zeroizing<String>),
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Key {
                certificate: None, ..
            } => "Credential::Key(..)",
            Self::Key {
                certificate: Some(_),
                ..
            } => "Credential::Certificate(..)",
            Self::Password(_) => "Credential::Password(..)",
        })
    }
}

/// A question a host asks the user while signing in. Its text is the host's
/// own, so it is untrusted: [`display`] has cleaned and shortened it, and a
/// UI shows it as what that host says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// The asking host's place in the route.
    pub hop: usize,
    /// The asking host, as `address:port`.
    pub host: String,
    /// The host's title for this round of questions; often empty.
    pub name: String,
    /// The host's instructions for this round, which may span lines; often
    /// empty.
    pub instructions: String,
    pub text: String,
    /// Whether the answer may be shown while it is typed.
    pub echo: bool,
}

/// Where the user's answer goes. `None`, or dropping it, declines to answer,
/// which ends the sign-in.
pub type Answer = oneshot::Sender<Option<Zeroizing<String>>>;

/// Puts a host's questions to the user.
pub trait Prompter: Send + Sync {
    /// Called on the SSH thread, so it must hand the question on and return.
    fn ask(&self, prompt: Prompt, answer: Answer);
}

/// Rounds of questions a host may ask before sign-in gives up.
const MAX_ROUNDS: usize = 10;
/// Questions a host may ask in one round.
const MAX_PROMPTS: usize = 8;
/// How long the user has for one answer. An OpenSSH server drops a sign-in
/// that takes longer than two minutes altogether.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
const TEXT_LIMIT: usize = 256;
const INSTRUCTIONS_LIMIT: usize = 1024;

/// Sign in to `hop`, the route's hop number `index`.
pub(super) async fn authenticate(
    session: &mut Handle<Verifier>,
    hop: &Hop,
    index: usize,
    prompter: Option<&dyn Prompter>,
    clock: &Clock,
) -> Result<()> {
    let user = hop.user.clone();
    let (result, password) = match &hop.credential {
        Credential::Key {
            private,
            certificate,
        } => {
            let key = Arc::new(decode_secret_key(private, None)?);
            let result = match certificate {
                Some(certificate) => {
                    let certificate = Certificate::from_openssh(certificate)?;
                    session
                        .authenticate_openssh_cert(user, key, certificate)
                        .await?
                }
                None => {
                    let hash = session.best_supported_rsa_hash().await?.flatten();
                    session
                        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, hash))
                        .await?
                }
            };
            (result, None)
        }
        Credential::Password(password) => (
            session
                .authenticate_password(user, password.as_str())
                .await?,
            Some(password),
        ),
    };
    let accepted = match result {
        AuthResult::Success => true,
        AuthResult::Failure {
            remaining_methods,
            partial_success,
        } => {
            // A host that accepted the credential and wants more goes on to
            // ask for it. So may one that refused a password, as PAM does to
            // ask for it itself; one that refused a key has given its answer.
            let asks = partial_success || password.is_some();
            if asks && remaining_methods.contains(&MethodKind::KeyboardInteractive) {
                // An accepted password is used up.
                let stored = password.filter(|_| !partial_success);
                keyboard_interactive(session, hop, index, stored, prompter, clock).await?
            } else {
                false
            }
        }
    };
    if accepted {
        Ok(())
    } else {
        Err(Error::AuthRejected {
            hop: index,
            host: hop.address(),
        })
    }
}

/// Answer the host's questions until it accepts or refuses the sign-in.
/// `stored` is a password the host has not been given yet; it answers one
/// question, the first that [`wants_password`].
async fn keyboard_interactive(
    session: &mut Handle<Verifier>,
    hop: &Hop,
    index: usize,
    mut stored: Option<&Zeroizing<String>>,
    prompter: Option<&dyn Prompter>,
    clock: &Clock,
) -> Result<bool> {
    let mut response = session
        .authenticate_keyboard_interactive_start(hop.user.clone(), None::<String>)
        .await?;
    // The question the stored password answered. Asked again, the host did
    // not take it, and the user is better told so than asked in its place.
    let mut answered_by_password = None;
    for _ in 0..MAX_ROUNDS {
        let (name, instructions, prompts) = match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => (name, instructions, prompts),
        };
        if prompts.len() > MAX_PROMPTS {
            return Ok(false);
        }
        let mut answers = Vec::with_capacity(prompts.len());
        match prompts.as_slice() {
            [only] if stored.is_some() && wants_password(only) => {
                answered_by_password = Some(only.prompt.clone());
                answers.extend(stored.take().cloned());
            }
            [only] if answered_by_password.as_ref() == Some(&only.prompt) => {
                return Ok(false);
            }
            _ => {
                for prompt in &prompts {
                    let Some(prompter) = prompter else {
                        return Ok(false);
                    };
                    let prompt = Prompt {
                        hop: index,
                        host: hop.address(),
                        name: display(&name, TEXT_LIMIT, false),
                        instructions: display(&instructions, INSTRUCTIONS_LIMIT, true),
                        text: display(&prompt.prompt, TEXT_LIMIT, false),
                        echo: prompt.echo,
                    };
                    answers.push(ask(prompter, clock, prompt).await?);
                }
            }
        }
        // russh takes plain strings; ours are wiped when `answers` drops.
        let answers = answers.iter().map(|answer| answer.to_string()).collect();
        response = session
            .authenticate_keyboard_interactive_respond(answers)
            .await?;
    }
    Ok(false)
}

/// Whether a stored password may answer a host's lone question: its answer
/// is hidden, and it does not read as a request for a one-time code, which
/// PAM may ask for before the password. A code question in another language
/// is taken for the password's, as every question was before the user could
/// be asked.
fn wants_password(prompt: &russh::client::Prompt) -> bool {
    const CODE: [&str; 6] = [
        "code",
        "otp",
        "one-time",
        "token",
        "verification",
        "yubikey",
    ];
    let text = prompt.prompt.to_lowercase();
    !prompt.echo && !CODE.iter().any(|word| text.contains(word))
}

/// Put one question to the user and wait for the answer, without the wait
/// counting against the time connecting may take.
async fn ask(prompter: &dyn Prompter, clock: &Clock, prompt: Prompt) -> Result<Zeroizing<String>> {
    let (answer, answered) = oneshot::channel();
    prompter.ask(prompt, answer);
    match clock
        .waiting(tokio::time::timeout(ANSWER_TIMEOUT, answered))
        .await
    {
        Ok(Ok(Some(answer))) => Ok(answer),
        // Declined, or whoever was to answer is gone.
        Ok(_) => Err(Error::Cancelled),
        Err(_) => Err(Error::PromptTimeout),
    }
}

/// A host's text made fit to show: no escape sequences, control characters,
/// or characters that reorder the text around them; at most `limit`
/// characters; on one line unless `lines`.
pub(super) fn display(text: &str, limit: usize, lines: bool) -> String {
    // The stripper drops every control character but the line feed.
    strip_ansi_escapes::strip_str(text)
        .chars()
        .map(|c| if c == '\n' && !lines { ' ' } else { c })
        .filter(|c| {
            let reorders = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
            *c == '\n' || !(c.is_control() || reorders)
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(limit)
        .collect()
}
