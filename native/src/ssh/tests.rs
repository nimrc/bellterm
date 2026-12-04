//! Sign-in against an in-process SSH server that asks its questions the way
//! PAM does behind OpenSSH, and the setup clock around them.

use super::{auth::display, *};
use crate::keys;
use russh::{
    MethodKind, MethodSet,
    keys::{PrivateKey, decode_secret_key},
    server::{self, Auth, Response},
};
use std::{borrow::Cow, collections::VecDeque, future::pending};
use zeroize::Zeroizing;

const PASSWORD: &str = "correct horse";
const CODE: &str = "123456";
const ASK_PASSWORD: (&str, bool) = ("Password: ", false);
const ASK_CODE: (&str, bool) = ("Verification code: ", false);

/// What a server's handler answers a sign-in attempt.
type Verdict = std::result::Result<Auth, russh::Error>;

/// One round of a host's questions, each with whether its answer echoes, and
/// the answers that pass it.
#[derive(Clone)]
struct Round {
    prompts: Vec<(&'static str, bool)>,
    answers: Vec<&'static str>,
}

fn round(prompts: &[(&'static str, bool)], answers: &[&'static str]) -> Round {
    Round {
        prompts: prompts.to_vec(),
        answers: answers.to_vec(),
    }
}

/// A host that offers keyboard-interactive after the first credential.
struct Host {
    /// Whether that credential is accepted with more to follow, as under
    /// `AuthenticationMethods publickey,keyboard-interactive`, not refused.
    accepts_first: bool,
    instructions: &'static str,
    rounds: Vec<Round>,
    round: usize,
    /// Whether an answer since the first question was wrong. Like PAM, the
    /// host asks everything before it says so.
    failed: bool,
    /// How often it then starts over rather than refuse the sign-in.
    patience: usize,
}

/// A host that refuses the first credential and asks everything itself.
fn pam(rounds: &[Round]) -> Host {
    Host {
        accepts_first: false,
        instructions: "",
        rounds: rounds.to_vec(),
        round: 0,
        failed: false,
        patience: 2,
    }
}

impl Host {
    fn first(&self, valid: bool) -> Auth {
        Auth::Reject {
            proceed_with_methods: Some(MethodSet::from(&[MethodKind::KeyboardInteractive][..])),
            partial_success: valid && self.accepts_first,
        }
    }
}

impl server::Handler for Host {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, password: &str) -> Verdict {
        Ok(self.first(password == PASSWORD))
    }

    async fn auth_publickey(&mut self, _: &str, _: &PublicKey) -> Verdict {
        Ok(self.first(true))
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Verdict {
        if let Some(response) = response {
            let given: Vec<_> = response
                .map(|answer| String::from_utf8_lossy(&answer).into_owned())
                .collect();
            self.failed |= given != self.rounds[self.round].answers;
            self.round += 1;
            if self.round == self.rounds.len() && self.failed {
                if self.patience == 0 {
                    return Ok(Auth::reject());
                }
                self.patience -= 1;
                self.failed = false;
                self.round = 0;
            }
        }
        Ok(match self.rounds.get(self.round) {
            None => Auth::Accept,
            Some(round) => Auth::Partial {
                name: Cow::Borrowed(""),
                instructions: Cow::Borrowed(self.instructions),
                prompts: round
                    .prompts
                    .iter()
                    .map(|(text, echo)| (Cow::Borrowed(*text), *echo))
                    .collect(),
            },
        })
    }
}

/// A user who answers the questions put to them from a list, `None` to
/// decline, and leaves any further question open.
#[derive(Default)]
struct User {
    replies: Mutex<VecDeque<Option<&'static str>>>,
    asked: Mutex<Vec<Prompt>>,
    open: Mutex<Vec<Answer>>,
    /// Set when a question is left open.
    stumped: AtomicBool,
}

impl User {
    fn replying(replies: &[Option<&'static str>]) -> Self {
        Self {
            replies: Mutex::new(replies.iter().copied().collect()),
            ..Self::default()
        }
    }

    /// The text of each question asked, and whether its answer echoes.
    fn asked(&self) -> Vec<(String, bool)> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|p| (p.text.clone(), p.echo)).collect()
    }
}

impl Prompter for User {
    fn ask(&self, prompt: Prompt, answer: Answer) {
        self.asked.lock().unwrap().push(prompt);
        match self.replies.lock().unwrap().pop_front() {
            Some(reply) => {
                let _ = answer.send(reply.map(|text| Zeroizing::new(text.to_owned())));
            }
            None => {
                self.open.lock().unwrap().push(answer);
                self.stumped.store(true, Ordering::Release);
            }
        }
    }
}

fn password() -> Credential {
    Credential::Password(Zeroizing::new(PASSWORD.to_owned()))
}

fn key() -> Credential {
    Credential::Key {
        private: keys::generate("user").unwrap().private,
        certificate: None,
    }
}

fn host_key() -> (PrivateKey, String) {
    let key = decode_secret_key(&keys::generate("host").unwrap().private, None).unwrap();
    let fingerprint = fingerprint(key.public_key());
    (key, fingerprint)
}

fn server_config(key: PrivateKey) -> Arc<server::Config> {
    Arc::new(server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..server::Config::default()
    })
}

/// `paused` lets a timer fire as soon as nothing else can run, so a test of
/// the two minutes a user has takes no time.
fn runtime(paused: bool) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(paused)
        .build()
        .unwrap()
}

/// Sign in to `host` as hop 1 of a route, with `user` to ask.
fn sign_in(host: Host, credential: Credential, user: Option<&User>) -> Result<()> {
    runtime(true).block_on(async {
        let (key, pinned) = host_key();
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(server::run_stream(server_config(key), theirs, host));
        let verifier = Verifier {
            pinned: Some(pinned),
            seen: Arc::default(),
        };
        let mut session = client::connect_stream(Arc::default(), ours, verifier)
            .await
            .unwrap();
        let hop = Hop {
            host: "box".into(),
            port: 22,
            user: "me".into(),
            credential,
            pinned: None,
        };
        let prompter = user.map(|user| user as &dyn Prompter);
        auth::authenticate(&mut session, &hop, 1, prompter, &Clock::default()).await
    })
}

fn rejected(result: &Result<()>) -> bool {
    matches!(result, Err(Error::AuthRejected { hop: 1, host }) if host == "box:22")
}

#[test]
fn a_stored_password_answers_the_hosts_lone_hidden_question_unasked() {
    let user = User::default();
    let host = pam(&[round(&[ASK_PASSWORD], &[PASSWORD])]);
    sign_in(host, password(), Some(&user)).unwrap();
    assert!(user.asked().is_empty());
}

#[test]
fn a_one_time_code_after_the_password_is_asked_of_the_user() {
    let user = User::replying(&[Some(CODE)]);
    let mut host = pam(&[
        round(&[ASK_PASSWORD], &[PASSWORD]),
        round(&[ASK_CODE], &[CODE]),
    ]);
    host.instructions = "Open your authenticator\r\n\x1b[31mnow\x1b[0m";
    sign_in(host, password(), Some(&user)).unwrap();
    assert_eq!(
        *user.asked.lock().unwrap(),
        [Prompt {
            hop: 1,
            host: "box:22".into(),
            name: String::new(),
            instructions: "Open your authenticator\nnow".into(),
            text: "Verification code:".into(),
            echo: false,
        }]
    );
}

#[test]
fn a_code_asked_before_the_password_is_not_answered_with_it() {
    // PAM asks in the order of its stack, which may put the code first.
    let user = User::replying(&[Some(CODE)]);
    let host = pam(&[
        round(&[ASK_CODE], &[CODE]),
        round(&[ASK_PASSWORD], &[PASSWORD]),
    ]);
    sign_in(host, password(), Some(&user)).unwrap();
    assert_eq!(user.asked(), [("Verification code:".to_owned(), false)]);

    for question in [
        "Passcode or option (1-2): ",
        "One-time password (OATH) for `me': ",
    ] {
        let user = User::replying(&[Some(CODE)]);
        let host = pam(&[
            round(&[(question, false)], &[CODE]),
            round(&[ASK_PASSWORD], &[PASSWORD]),
        ]);
        sign_in(host, password(), Some(&user)).unwrap();
        assert_eq!(user.asked().len(), 1, "{question}");
    }
}

#[test]
fn a_host_that_took_the_key_or_password_asks_the_user_for_the_rest() {
    for credential in [key(), password()] {
        let user = User::replying(&[Some(CODE)]);
        let mut host = pam(&[round(&[ASK_CODE], &[CODE])]);
        host.accepts_first = true;
        sign_in(host, credential, Some(&user)).unwrap();
        // A password the host already took is not offered to it again.
        assert_eq!(user.asked(), [("Verification code:".to_owned(), false)]);
    }
}

#[test]
fn a_refused_key_is_not_followed_by_questions() {
    let user = User::replying(&[Some(CODE)]);
    let host = pam(&[round(&[ASK_CODE], &[CODE])]);
    assert!(rejected(&sign_in(host, key(), Some(&user))));
    assert!(user.asked().is_empty());
}

#[test]
fn the_password_question_again_means_the_stored_password_was_refused() {
    let user = User::replying(&[Some("another"), Some("another")]);
    let host = pam(&[round(&[ASK_PASSWORD], &["another"])]);
    assert!(rejected(&sign_in(host, password(), Some(&user))));
    assert!(user.asked().is_empty());

    // Also when the host first asked for more, as PAM does before failing.
    let user = User::replying(&[Some(CODE)]);
    let host = pam(&[
        round(&[ASK_PASSWORD], &["another"]),
        round(&[ASK_CODE], &[CODE]),
    ]);
    assert!(rejected(&sign_in(host, password(), Some(&user))));
    assert_eq!(user.asked(), [("Verification code:".to_owned(), false)]);
}

#[test]
fn questions_the_password_cannot_answer_alone_all_go_to_the_user() {
    // Two at once, and a lone one whose answer echoes.
    let user = User::replying(&[Some("me"), Some(PASSWORD), Some(CODE)]);
    let host = pam(&[
        round(&[("Login: ", true), ASK_PASSWORD], &["me", PASSWORD]),
        round(&[("Code: ", true)], &[CODE]),
    ]);
    sign_in(host, password(), Some(&user)).unwrap();
    assert_eq!(
        user.asked(),
        [
            ("Login:".to_owned(), true),
            ("Password:".to_owned(), false),
            ("Code:".to_owned(), true)
        ]
    );
}

#[test]
fn a_wrong_answer_lets_the_user_try_again_while_the_host_does() {
    let user = User::replying(&[Some("000000"), Some(CODE)]);
    let mut host = pam(&[round(&[ASK_CODE], &[CODE])]);
    host.accepts_first = true;
    sign_in(host, key(), Some(&user)).unwrap();
    assert_eq!(user.asked().len(), 2);
}

#[test]
fn declining_a_question_cancels_the_sign_in() {
    let user = User::replying(&[None]);
    let host = pam(&[
        round(&[ASK_PASSWORD], &[PASSWORD]),
        round(&[ASK_CODE], &[CODE]),
    ]);
    let result = sign_in(host, password(), Some(&user));
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn a_question_left_unanswered_times_out() {
    let user = User::default();
    let mut host = pam(&[round(&[ASK_CODE], &[CODE])]);
    host.accepts_first = true;
    let result = sign_in(host, key(), Some(&user));
    assert!(matches!(result, Err(Error::PromptTimeout)));
    assert_eq!(user.open.lock().unwrap().len(), 1);
}

#[test]
fn without_anyone_to_ask_a_question_is_a_rejection() {
    let host = pam(&[
        round(&[ASK_PASSWORD], &[PASSWORD]),
        round(&[ASK_CODE], &[CODE]),
    ]);
    assert!(rejected(&sign_in(host, password(), None)));
}

#[test]
fn a_host_may_not_ask_without_end() {
    // Every answer is wrong, and this host never tires of asking again.
    let user = User::replying(&[Some("no"); 32]);
    let mut host = pam(&[round(&[ASK_CODE], &[CODE])]);
    host.accepts_first = true;
    host.patience = usize::MAX;
    assert!(rejected(&sign_in(host, key(), Some(&user))));
    assert_eq!(user.asked().len(), 10);

    // Nor more at once than a user would sit through.
    let user = User::replying(&[Some(CODE); 9]);
    let mut host = pam(&[round(&[ASK_CODE; 9], &[CODE; 9])]);
    host.accepts_first = true;
    assert!(rejected(&sign_in(host, key(), Some(&user))));
    assert!(user.asked().is_empty());
}

#[test]
fn a_hosts_text_is_cleaned_before_it_is_shown() {
    assert_eq!(display("  Password: ", 256, false), "Password:");
    assert_eq!(
        display("\x1b[2J\x1b]0;title\x07Code\x08\x00:", 256, false),
        "Code:"
    );
    assert_eq!(display("one\r\ntwo\tthree", 256, false), "one twothree");
    assert_eq!(display("one\r\ntwo", 256, true), "one\ntwo");
    // Overrides and isolates would let a host show other text than it sent.
    assert_eq!(display("\u{202E}drowssaP\u{2066}", 256, false), "drowssaP");
    assert_eq!(display("\u{85}né\u{9b}", 256, false), "né");
    assert_eq!(display(&"é".repeat(300), 256, false), "é".repeat(256));
}

#[test]
fn time_spent_waiting_for_the_user_is_off_the_clock() {
    // Far enough apart that a busy machine cannot blur them.
    let limit = Duration::from_millis(100);
    let long = Duration::from_millis(800);
    let clock = Clock::default();
    let waited = runtime(false).block_on(clock.limit(limit, || true, async {
        clock.waiting(tokio::time::sleep(long)).await;
    }));
    assert_eq!(waited, Some(()));
    // Work that long with no one to wait for runs out of time.
    let clock = Clock::default();
    let started = Instant::now();
    let overran = runtime(false).block_on(clock.limit(limit, || true, async {
        tokio::time::sleep(long).await;
    }));
    assert_eq!(overran, None);
    assert!(started.elapsed() >= limit && started.elapsed() < long);
}

#[test]
fn work_nobody_waits_for_is_dropped() {
    let clock = Clock::default();
    let started = Instant::now();
    let dropped =
        runtime(false).block_on(clock.limit(Duration::from_secs(60), || false, pending::<()>()));
    assert_eq!(dropped, None);
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// The test host on a loopback port: its route, and a receiver that hears
/// when the connection to it has ended.
fn listening(host: Host) -> (Route, mpsc::Receiver<()>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let (key, pinned) = host_key();
    let (ended, hears) = mpsc::channel();
    thread::spawn(move || {
        runtime(false).block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let session = server::run_stream(server_config(key), stream, host).await;
            let _ = session.unwrap().await;
            let _ = ended.send(());
        });
    });
    let route = Route {
        hops: vec![Hop {
            host: "127.0.0.1".into(),
            port,
            user: "me".into(),
            credential: password(),
            pinned: Some(pinned),
        }],
        session: "default".into(),
        keepalive: None,
        relay: None,
    };
    (route, hears)
}

#[test]
fn a_whole_connection_carries_the_question_to_the_user() {
    let (route, hears) = listening(pam(&[
        round(&[ASK_PASSWORD], &[PASSWORD]),
        round(&[ASK_CODE], &[CODE]),
    ]));
    let address = route.hops[0].address();
    let user = Arc::new(User::replying(&[Some(CODE)]));
    let prompter: Arc<dyn Prompter> = user.clone();
    let remote = Remote::connect(route, Some(prompter), &AtomicBool::new(false)).unwrap();
    assert_eq!(user.asked(), [("Verification code:".to_owned(), false)]);
    let asked = user.asked.lock().unwrap();
    assert_eq!((asked[0].hop, &asked[0].host), (0, &address));
    drop(remote);
    hears.recv_timeout(Duration::from_secs(10)).unwrap();
}

#[test]
fn giving_up_at_a_question_lets_the_connection_go() {
    let (route, hears) = listening(pam(&[
        round(&[ASK_PASSWORD], &[PASSWORD]),
        round(&[ASK_CODE], &[CODE]),
    ]));
    // The user leaves the question open, which is when the caller stops.
    let user = Arc::new(User::default());
    let prompter: Arc<dyn Prompter> = user.clone();
    let result = Remote::connect(route, Some(prompter), &user.stumped);
    assert!(matches!(result, Err(Error::Cancelled)));
    // Not after the two minutes the user had to answer.
    hears.recv_timeout(Duration::from_secs(10)).unwrap();
}
