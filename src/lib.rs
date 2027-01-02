use std::{
    borrow::Cow,
    fmt::{self, Write as _},
    fs, io, mem,
    num::NonZeroU32,
    path::Path,
    str::FromStr,
    sync::Arc,
};

use gix::{
    clone, create,
    open::{self, Permissions},
    remote,
    url::Scheme,
    Url,
};
use tracing::debug;

mod http;
use http::ConnectionExt;
pub use http::{HttpBody, HttpClient, HttpResponse, HttpResponseFuture};

mod progress_tracing;
use progress_tracing::TracingProgress;

mod cancellation_token;
pub use cancellation_token::{GitCancelOnDrop, GitCancellationToken};

mod error;
pub use error::{GitError, GitErrorFrame, GitUrlParseError};

#[derive(Clone)]
pub struct GitUrl(Url);

impl fmt::Debug for GitUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("GitUrl")
            .field(&format_args!("{self}"))
            .finish()
    }
}

/// The URL for logs and error messages, with its user name and password
/// replaced by `<redacted>` where they may be a secret:
///
/// - over HTTP(S), when it has a user name, since a token is often passed
///   there, as in `https://<token>@github.com/owner/repo`;
/// - for any URL with a password.
///
/// Over HTTP(S) its query and fragment are replaced too, as a signed URL
/// carries its token there.
///
/// The login of an SSH URL (`git@github.com:owner/repo`) is kept. Use
/// [`GitUrl::unredacted`] for the URL to pass on, e.g. to cargo.
impl fmt::Display for GitUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = &self.0;
        // gix takes `HTTPS` for the name of a helper, but it is logged first.
        let scheme = url.scheme.as_str();
        let http = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        let redact_userinfo = url.password().is_some() || (url.user().is_some() && http);
        write_url(url, redact_userinfo, http, f)
    }
}

impl GitUrl {
    /// The whole URL, user name and password included, to pass on, e.g. to
    /// another program. Never log it, see [`Display`](fmt::Display).
    pub fn unredacted(&self) -> impl fmt::Display + '_ {
        Unredacted(&self.0)
    }
}

/// See [`GitUrl::unredacted`].
struct Unredacted<'a>(&'a Url);

impl fmt::Display for Unredacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_url(self.0, false, false, f)
    }
}

/// Write `url` straight to `f` with gix-url's `write_to`, without cloning
/// it or serializing it into a buffer first like its `Display` does.
fn write_url(
    url: &Url,
    redact_userinfo: bool,
    redact_query: bool,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    let mut out = RedactingWriter {
        f,
        redact_query,
        state: if redact_userinfo {
            RedactState::Scheme(0)
        } else {
            RedactState::Rest
        },
    };
    url.write_to(&mut out).map_err(|_| fmt::Error)
}

enum RedactState {
    /// How much of the `://` before the user name was seen.
    Scheme(u8),
    /// Dropping the user name and password, up to the `@` after them (an
    /// `@` in them is percent-encoded).
    Userinfo,
    Rest,
    /// Dropping the query or fragment, after writing `<redacted>` once in
    /// their place if `false`.
    Query(bool),
}

/// Writes a URL to `f`, replacing its user name and password, and its query
/// and fragment if `redact_query`.
struct RedactingWriter<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,
    redact_query: bool,
    state: RedactState,
}

impl RedactingWriter<'_, '_> {
    /// Like `String::from_utf8_lossy`, without allocating.
    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.utf8_chunks() {
            self.f.write_str(chunk.valid()).map_err(io::Error::other)?;
            if !chunk.invalid().is_empty() {
                self.f
                    .write_char(char::REPLACEMENT_CHARACTER)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }
}

impl io::Write for RedactingWriter<'_, '_> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let len = buf.len();
        while !buf.is_empty() {
            match self.state {
                RedactState::Scheme(seen) => {
                    let mut seen = seen;
                    let end = buf
                        .iter()
                        .position(|&b| {
                            seen = match (seen, b) {
                                (_, b':') => 1,
                                (1 | 2, b'/') => seen + 1,
                                _ => 0,
                            };
                            seen == 3
                        })
                        .map_or(buf.len(), |i| i + 1);
                    self.write_bytes(&buf[..end])?;
                    buf = &buf[end..];
                    self.state = if seen == 3 {
                        RedactState::Userinfo
                    } else {
                        RedactState::Scheme(seen)
                    };
                }
                RedactState::Userinfo => match buf.iter().position(|&b| b == b'@') {
                    Some(at) => {
                        self.write_bytes(b"<redacted>")?;
                        buf = &buf[at..];
                        self.state = RedactState::Rest;
                    }
                    None => buf = &[],
                },
                RedactState::Rest => {
                    let query = buf
                        .iter()
                        .position(|&b| b == b'?' || b == b'#')
                        .filter(|_| self.redact_query);
                    let end = query.map_or(buf.len(), |i| i + 1);
                    self.write_bytes(&buf[..end])?;
                    buf = &buf[end..];
                    if query.is_some() {
                        self.state = RedactState::Query(false);
                    }
                }
                RedactState::Query(written) => {
                    if !written {
                        self.write_bytes(b"<redacted>")?;
                        self.state = RedactState::Query(true);
                    }
                    buf = &[];
                }
            }
        }
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl FromStr for GitUrl {
    type Err = GitUrlParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let url = Url::try_from(s).map_err(|err| GitError::new(redact_parse_error(s, err)))?;
        // gix rejects these when connecting, but with the whole URL, password
        // included, in its error. gix parses the userinfo of a file URL as
        // (part of) its host, which it rejects too.
        let unused = match url.scheme {
            Scheme::Git => url.user().is_some() || url.password().is_some(),
            Scheme::File => {
                url.host().is_some() || url.user().is_some() || url.password().is_some()
            }
            _ => false,
        };
        if unused {
            return Err(GitError::new(unused_parts_error(s, &url.scheme)));
        }
        Ok(Self(url))
    }
}

/// The error for a URL with parts its `scheme` never uses, e.g. a user name
/// or password, with the input's userinfo replaced.
#[cold]
fn unused_parts_error(s: &str, scheme: &Scheme) -> gix::Error {
    let input = redact_url(s).unwrap_or_else(|| s.to_owned());
    gix::error::Message::new(format!(
        "The URL has parts the {scheme} protocol does not use"
    ))
    .with_input(input)
    .validation_error()
}

/// gix puts the whole input in its parse error, so a URL with a token or
/// password would show it in the error message.
///
/// Parse the input again with its userinfo and query replaced, which gives the
/// same error without the secret.
#[cold]
fn redact_parse_error(s: &str, err: gix::Error) -> gix::Error {
    let Some(redacted) = redact_url(s) else {
        return err;
    };
    match Url::try_from(redacted.as_str()) {
        Err(err) => err,
        // The userinfo or query itself was invalid.
        Ok(_) => gix::error::Message::new("URL can not be parsed as valid URL")
            .with_input(redacted)
            .validation_error(),
    }
}

/// Replace everything before the last `@`, after the `scheme://` if there is
/// one, and over HTTP(S) the query and fragment.
///
/// gix can split the authority at a raw `/`, `?` or `#` in a password, so this
/// does not look for the end of the authority: with an `@` after a `?`,
/// everything is replaced. On the error path, redacting too much is fine.
fn redact_url(url: &str) -> Option<String> {
    let start = url.find("://").map_or(0, |i| i + 3);
    let at = url[start..].rfind('@').map(|i| start + i);
    let query = url[start..]
        .find(['?', '#'])
        .map(|i| start + i + 1)
        .filter(|&i| {
            let url_start = url[..start].to_ascii_lowercase();
            i < url.len() && (url_start.ends_with("https://") || url_start.ends_with("http://"))
        });
    Some(match (at, query) {
        (None, None) => return None,
        (Some(at), Some(query)) if query > at => {
            format!("{}<redacted>{}<redacted>", &url[..start], &url[at..query])
        }
        (Some(_), Some(_)) => format!("{}<redacted>", &url[..start]),
        (Some(at), None) => format!("{}<redacted>{}", &url[..start], &url[at..]),
        (None, Some(query)) => format!("{}<redacted>", &url[..query]),
    })
}

/// [`redact_url`] for the url in an error message of gix, up to the `"` after it.
fn redact_message(message: &str) -> Option<String> {
    let start = message.find("://")?;
    let end = message
        .rfind('"')
        .filter(|&end| end > start)
        .unwrap_or(message.len());
    redact_url(&message[..end]).map(|url| url + &message[end..])
}

/// Which commit of a remote repository to check out, like the
/// `--branch`, `--tag` and `--rev` options of `cargo install --git`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum GitReference<'a> {
    /// The commit the remote `HEAD` points to, usually the tip of the
    /// default branch.
    #[default]
    DefaultBranch,
    /// The tip of a branch, e.g. `main`.
    Branch(&'a str),
    /// A tag, e.g. `v1.0.0`.
    Tag(&'a str),
    /// A full commit hash, a full ref name like `refs/pull/1/head`, or any
    /// other revision git understands, such as an abbreviated commit hash.
    ///
    /// Only full commit hashes and full ref names can be fetched on their
    /// own; anything else needs every branch and tag with their whole
    /// history, so it is much slower.
    Rev(&'a str),
}

impl fmt::Display for GitReference<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DefaultBranch => f.write_str("default branch"),
            Self::Branch(branch) => write!(f, "branch {branch}"),
            Self::Tag(tag) => write!(f, "tag {tag}"),
            Self::Rev(rev) => write!(f, "rev {rev}"),
        }
    }
}

/// How [`Repository::shallow_clone_reference`] fetches a [`GitReference`].
enum Fetch<'a> {
    /// Fetch the remote `HEAD` with depth 1.
    DefaultBranch,
    /// Fetch only this refspec source with depth 1 and detach `HEAD` onto it.
    Revision(Cow<'a, str>),
    /// Fetch every branch and tag with full history, then resolve the
    /// revision locally.
    Everything(&'a str),
}

impl<'a> Fetch<'a> {
    fn new(reference: GitReference<'a>) -> Self {
        match reference {
            GitReference::DefaultBranch => Self::DefaultBranch,
            GitReference::Branch(branch) => Self::Revision(format!("refs/heads/{branch}").into()),
            GitReference::Tag(tag) => Self::Revision(format!("refs/tags/{tag}").into()),
            GitReference::Rev(rev)
                if rev.starts_with("refs/")
                    || rev == "HEAD"
                    || gix::ObjectId::from_hex(rev.as_bytes()).is_ok() =>
            {
                Self::Revision(rev.into())
            }
            GitReference::Rev(rev) => Self::Everything(rev),
        }
    }
}

/// Resolve `rev` to a commit, like `git rev-parse <rev>^{commit}` would
/// for a ref name or an abbreviated commit hash, in a repository fetched
/// with [`Fetch::Everything`].
///
/// `gix`'s rev-parse is behind its `revision` feature, which pulls in a lot
/// more than this needs.
fn resolve_rev(repo: &gix::Repository, rev: &str) -> Result<gix::ObjectId, gix::Error> {
    use gix::error::{message, ResultExt};

    // The order git looks up a short ref name in, see gitrevisions(7),
    // with branches under `refs/remotes/origin/` as clone puts them there.
    for prefix in ["refs/tags/", "refs/remotes/origin/"] {
        if let Some(mut reference) = repo.try_find_reference(format!("{prefix}{rev}").as_str())? {
            return Ok(reference.peel_to_commit()?.id);
        }
    }

    if rev.len() >= 4 {
        if let Ok(prefix) = gix::hash::Prefix::from_hex(rev) {
            match repo.objects.lookup_prefix(prefix, None).or_error()? {
                Some(Ok(id)) => return Ok(repo.find_object(id)?.peel_to_commit()?.id),
                Some(Err(())) => {
                    return Err(message!("The abbreviated commit hash {rev} is ambiguous")
                        .validation_error())
                }
                None => {}
            }
        }
    }

    Err(message!("The remote has no branch, tag or commit matching {rev}").not_found_error())
}

/// Opens, creates or clones a [`Repository`], see [`Repository::builder`].
#[derive(Clone, Default)]
pub struct RepositoryBuilder {
    http_client: Option<Arc<dyn HttpClient>>,
    cancellation_token: Option<GitCancellationToken>,
}

impl fmt::Debug for RepositoryBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RepositoryBuilder").finish_non_exhaustive()
    }
}

impl RepositoryBuilder {
    /// Send the HTTP(S) requests with `client`, instead of the client gix makes.
    ///
    /// [`RepositoryBuilder::shallow_clone_reference`] and
    /// [`Repository::fetch_head`] then have to be called within a running tokio
    /// runtime, but not in async code, where they panic: use
    /// [`tokio::task::spawn_blocking`].
    pub fn http_client(self, client: Arc<dyn HttpClient>) -> Self {
        Self {
            http_client: Some(client),
            ..self
        }
    }

    /// Cancel [`RepositoryBuilder::shallow_clone_reference`] with `token`.
    ///
    /// [`Repository::fetch_head`] takes its own.
    pub fn cancellation_token(self, token: GitCancellationToken) -> Self {
        Self {
            cancellation_token: Some(token),
            ..self
        }
    }

    /// See [`Repository::open`].
    pub fn open(&self, path: &Path) -> Result<Repository, GitError> {
        Repository::open(path).map(|repo| self.configure(repo))
    }

    /// See [`Repository::init`].
    pub fn init(&self, path: &Path) -> Result<Repository, GitError> {
        Repository::init(path).map(|repo| self.configure(repo))
    }

    /// See [`Repository::shallow_clone_reference`].
    pub fn shallow_clone_reference(
        &self,
        url: GitUrl,
        path: &Path,
        reference: GitReference<'_>,
    ) -> Result<Repository, GitError> {
        Repository::clone_with_worktree(
            url,
            path,
            reference,
            self.http_client.clone(),
            self.cancellation_token.clone(),
        )
        .map(|repo| self.configure(repo))
    }

    fn configure(&self, repo: Repository) -> Repository {
        Repository {
            http_client: self.http_client.clone(),
            ..repo
        }
    }
}

pub struct Repository {
    repo: gix::ThreadSafeRepository,
    /// For [`Repository::fetch_head`].
    http_client: Option<Arc<dyn HttpClient>>,
}

impl fmt::Debug for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Repository")
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

impl Repository {
    fn new(repo: gix::Repository) -> Self {
        Self {
            repo: repo.into(),
            http_client: None,
        }
    }

    /// Make a repository with other options than the defaults, e.g. an
    /// [`HttpClient`].
    pub fn builder() -> RepositoryBuilder {
        RepositoryBuilder::default()
    }

    fn prepare_fetch(
        url: GitUrl,
        path: &Path,
        kind: create::Kind,
    ) -> Result<clone::PrepareFetch, gix::Error> {
        Ok(clone::PrepareFetch::new(
            url.0.to_bstring(),
            path,
            kind,
            create::Options {
                destination_must_be_empty: Some(true),
                ..Default::default()
            },
            open::Options::default().permissions(Permissions::all()),
        )?
        .with_shallow(remote::fetch::Shallow::DepthAtRemote(
            NonZeroU32::new(1).unwrap(),
        )))
    }

    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    ///
    /// Progress is logged every 0.5s when called within a tokio runtime, and
    /// only once otherwise.
    pub fn shallow_clone_bare(
        url: GitUrl,
        path: &Path,
        cancellation_token: Option<GitCancellationToken>,
    ) -> Result<Self, GitError> {
        debug!("Shallow cloning {url} to {}", path.display());

        let cancellation_token = cancellation_token.unwrap_or_default();
        Ok(Self::new(
            Self::prepare_fetch(url, path, create::Kind::Bare)
                .map_err(GitError::new)?
                .fetch_only(&mut TracingProgress::new("Cloning bare"), &|| {
                    cancellation_token.is_cancelled()
                })
                .map_err(GitError::new)?
                .0,
        ))
    }

    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    ///
    /// Progress is logged every 0.5s when called within a tokio runtime, and
    /// only once otherwise.
    pub fn shallow_clone(
        url: GitUrl,
        path: &Path,
        cancellation_token: Option<GitCancellationToken>,
    ) -> Result<Self, GitError> {
        Self::shallow_clone_reference(url, path, GitReference::DefaultBranch, cancellation_token)
    }

    /// Clone `url` to `path` with a worktree checked out at `reference`.
    ///
    /// The clone is shallow (depth 1) unless `reference` is a
    /// [`GitReference::Rev`] that is neither a full commit hash nor a full
    /// ref name, e.g. an abbreviated commit hash: that needs the whole
    /// history of every branch and tag to be resolved.
    ///
    /// For anything but [`GitReference::DefaultBranch`], `HEAD` is detached.
    ///
    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    ///
    /// Progress is logged every 0.5s when called within a tokio runtime, and
    /// only once otherwise.
    pub fn shallow_clone_reference(
        url: GitUrl,
        path: &Path,
        reference: GitReference<'_>,
        cancellation_token: Option<GitCancellationToken>,
    ) -> Result<Self, GitError> {
        Self::clone_with_worktree(url, path, reference, None, cancellation_token)
    }

    fn clone_with_worktree(
        url: GitUrl,
        path: &Path,
        reference: GitReference<'_>,
        http_client: Option<Arc<dyn HttpClient>>,
        cancellation_token: Option<GitCancellationToken>,
    ) -> Result<Self, GitError> {
        fn inner(
            url: GitUrl,
            path: &Path,
            fetch: Fetch<'_>,
            http_client: Option<Arc<dyn HttpClient>>,
            should_interrupt: &(dyn Fn() -> bool + Sync),
        ) -> Result<gix::Repository, gix::Error> {
            let mut progress = TracingProgress::new("Cloning with worktree");

            let mut prepare = Repository::prepare_fetch(url, path, create::Kind::WithWorktree)?;
            if let Some(client) = http_client {
                prepare = prepare.configure_connection(move |connection| {
                    connection.set_http_client(client.clone())
                });
            }
            match &fetch {
                Fetch::DefaultBranch => {}
                Fetch::Revision(revision) => {
                    prepare = prepare.with_revision(Some(&**revision))?;
                }
                Fetch::Everything(_) => {
                    prepare = prepare.with_shallow(remote::fetch::Shallow::NoChange);
                }
            }

            let mut checkout = prepare
                .fetch_then_checkout(&mut progress, should_interrupt)?
                .0;

            if let Fetch::Everything(rev) = &fetch {
                let repo = checkout.repo();
                let commit = resolve_rev(repo, rev)?;
                // Without dereferencing, so `HEAD` becomes detached instead of
                // moving the branch it points to.
                repo.reference(
                    "HEAD",
                    commit,
                    gix::refs::transaction::PreviousValue::Any,
                    format!("checkout: moving to {rev}"),
                )?;
            }

            let repo = checkout.main_worktree(&mut progress, should_interrupt)?.0;
            // gix returns what it has checked out so far when interrupted.
            if should_interrupt() {
                drop(repo);
                // All of it is ours, as `prepare_fetch` needs `path` to be empty.
                fs::remove_dir_all(path).ok();
                return Err(gix::error::message("The checkout was cancelled").cancelled_error());
            }
            Ok(repo)
        }

        debug!(
            "Shallow cloning {} at {reference} to {} with worktree",
            url,
            path.display()
        );

        let cancellation_token = cancellation_token.unwrap_or_default();
        inner(url, path, Fetch::new(reference), http_client, &|| {
            cancellation_token.is_cancelled()
        })
        .map(Self::new)
        .map_err(GitError::new)
    }

    /// Open an existing repository at `path`, e.g. one created by
    /// [`Repository::shallow_clone_bare`] or [`Repository::init`] earlier.
    ///
    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    pub fn open(path: &Path) -> Result<Self, GitError> {
        debug!("Opening git repository at {}", path.display());

        gix::open_opts(
            path,
            open::Options::default().permissions(Permissions::all()),
        )
        .map(Self::new)
        .map_err(GitError::new)
    }

    /// Create an empty, non-bare repository at `path`, to be filled with
    /// [`Repository::fetch_head`].
    ///
    /// The worktree is never checked out, but a non-bare layout (`path/.git`)
    /// is what cargo uses for its registry index clones.
    ///
    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    pub fn init(path: &Path) -> Result<Self, GitError> {
        debug!("Initializing git repository at {}", path.display());

        gix::init(path).map(Self::new).map_err(GitError::new)
    }

    /// Whether the repository is shallow, i.e. was cloned or fetched with
    /// a limited depth.
    pub fn is_shallow(&self) -> Result<bool, GitError> {
        self.repo
            .to_thread_local()
            .is_shallow()
            .map_err(GitError::new)
    }

    /// Fetch the commit `HEAD` of `url` points to into
    /// [`Repository::FETCHED_HEAD`] (`refs/remotes/origin/HEAD`), the
    /// refspec cargo uses to update its registry index clones.
    ///
    /// If `shallow` is true, fetch with depth 1, otherwise fetch the history
    /// as well. The local `HEAD` is left alone; read the fetched tree with
    /// [`Repository::get_entry_data_by_ref_and_path`].
    ///
    /// Only the objects the local repository does not have yet are sent, so
    /// this is usually much cheaper than cloning again. Objects that are no
    /// longer reachable are not removed.
    ///
    /// Returns `true` if a pack was received, `false` if the local repository
    /// already had everything.
    ///
    /// WARNING: This is a blocking operation, if you want to use it in
    /// async context then you must wrap the call in [`tokio::task::spawn_blocking`].
    ///
    /// Progress is logged every 0.5s when called within a tokio runtime, and
    /// only once otherwise.
    pub fn fetch_head(
        &self,
        url: GitUrl,
        shallow: bool,
        cancellation_token: Option<GitCancellationToken>,
    ) -> Result<bool, GitError> {
        fn inner(
            this: &Repository,
            url: Url,
            shallow: bool,
            should_interrupt: &(dyn Fn() -> bool + Sync),
        ) -> Result<bool, gix::Error> {
            let mut repo = this.repo.to_thread_local();
            // Like cargo: no reflog for the ref update, which would need a
            // committer (unset e.g. on CI) and only grow on every fetch.
            {
                let mut config = repo.config_snapshot_mut();
                config.set_value(&gix::config::tree::Core::LOG_ALL_REF_UPDATES, "false")?;
                config.commit()?;
            }
            let mut progress = TracingProgress::new("Fetching");

            // An anonymous remote, as cargo's index clones have no `origin`
            // configured, and cargo fetches from the URL the same way.
            let prepare = repo
                .remote_at(url.to_bstring())?
                .with_refspecs(Some(Repository::FETCH_REFSPEC), remote::Direction::Fetch)?
                .with_fetch_tags(remote::fetch::Tags::None)
                .connect(remote::Direction::Fetch)?
                .with_http_client(this.http_client.clone())?
                .prepare_fetch(&mut progress, Default::default())?;

            // A shallow fetch always negotiates and receives a pack, even
            // if the remote `HEAD` has not moved, so check that first.
            let remote_head = prepare
                .ref_map()
                .mappings
                .iter()
                .find_map(|mapping| mapping.remote.as_id());
            let local_head = repo
                .try_find_reference(Repository::FETCHED_HEAD)?
                .map(|reference| reference.into_fully_peeled_id())
                .transpose()?;
            if let (Some(remote_head), Some(local_head)) = (remote_head, local_head) {
                if remote_head == local_head.detach() {
                    debug!("{} is up to date", Repository::FETCHED_HEAD);
                    return Ok(false);
                }
            }

            let shallow = if shallow {
                remote::fetch::Shallow::DepthAtRemote(NonZeroU32::new(1).unwrap())
            } else {
                remote::fetch::Shallow::NoChange
            };
            let outcome = prepare
                .with_shallow(shallow)
                .receive(&mut progress, should_interrupt)?;

            let received_pack = matches!(outcome.status, remote::fetch::Status::Change { .. });
            debug!(received_pack, "Fetched HEAD");

            Ok(received_pack)
        }

        debug!("Fetching HEAD of {url} (shallow: {shallow})");

        let cancellation_token = cancellation_token.unwrap_or_default();
        inner(self, url.0, shallow, &|| cancellation_token.is_cancelled()).map_err(GitError::new)
    }

    /// The refspec [`Repository::fetch_head`] fetches, the same as cargo's.
    const FETCH_REFSPEC: &'static str = "+HEAD:refs/remotes/origin/HEAD";

    /// The ref [`Repository::fetch_head`] writes the remote `HEAD` to.
    pub const FETCHED_HEAD: &'static str = Self::FETCH_REFSPEC.split_at("+HEAD:".len()).1;

    /// Path to the repository's git directory, e.g. `path/.git` for a
    /// non-bare one or the repository itself for a bare one.
    pub fn git_dir(&self) -> &Path {
        self.repo.git_dir()
    }

    /// Read the file at `path` in the tree of the commit `reference` points
    /// to, e.g. [`Repository::FETCHED_HEAD`].
    ///
    /// Returns `None` if there is no such file.
    pub fn get_entry_data_by_ref_and_path(
        &self,
        reference: &str,
        path: impl AsRef<Path>,
    ) -> Result<Option<Vec<u8>>, GitError> {
        fn inner(
            this: &Repository,
            reference: &str,
            path: &Path,
        ) -> Result<Option<Vec<u8>>, gix::Error> {
            let repo = this.repo.to_thread_local();
            let commit = repo
                .find_reference(reference)?
                .into_fully_peeled_id()?
                .object()?
                .try_into_commit()?;

            let data = match commit.tree()?.peel_to_entry_by_path(path)? {
                Some(entry) => Some(mem::take(&mut entry.object()?.data)),
                None => None,
            };
            Ok(data)
        }

        inner(self, reference, path.as_ref()).map_err(GitError::new)
    }

    #[inline(always)]
    pub fn get_head_commit_entry_data_by_path(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<Vec<u8>>, GitError> {
        fn inner(this: &Repository, path: &Path) -> Result<Option<Vec<u8>>, gix::Error> {
            Ok(
                if let Some(entry) = this
                    .repo
                    .to_thread_local()
                    .head_commit()?
                    .tree()?
                    .peel_to_entry_by_path(path)?
                {
                    Some(mem::take(&mut entry.object()?.data))
                } else {
                    None
                },
            )
        }

        inner(self, path.as_ref()).map_err(GitError::new)
    }

    pub fn get_head_commit_hash(&self) -> Result<impl fmt::Display, GitError> {
        Ok(self
            .repo
            .to_thread_local()
            .head_commit()
            .map_err(GitError::new)?
            .id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_url() {
        for (url, expected) in [
            (
                "https://ghp_token@github.com/owner/repo",
                "https://<redacted>@github.com/owner/repo",
            ),
            (
                "https://user:token@example.com/repo.git",
                "https://<redacted>@example.com/repo.git",
            ),
            (
                "https://github.com/owner/repo",
                "https://github.com/owner/repo",
            ),
            // A signed URL has its token in the query.
            (
                "https://example.com/repo?X-Amz-Signature=token",
                "https://example.com/repo?<redacted>",
            ),
            (
                "https://user:token@example.com/repo#token",
                "https://<redacted>@example.com/repo#<redacted>",
            ),
            ("https://example.com/repo?", "https://example.com/repo?"),
            (
                "HTTPS://token@example.com/repo?sig=token",
                "HTTPS://<redacted>@example.com/repo?<redacted>",
            ),
            // Over SSH a `?` is part of the path.
            (
                "ssh://git@github.com/owner/repo?.git",
                "ssh://git@github.com/owner/repo?.git",
            ),
            // An `@` in the user name is percent-encoded.
            (
                "https://us%40er:token@example.com/repo.git",
                "https://<redacted>@example.com/repo.git",
            ),
            // A password is a secret over SSH too.
            (
                "ssh://git:secret@github.com/owner/repo.git",
                "ssh://<redacted>@github.com/owner/repo.git",
            ),
            // The login is not a secret over SSH.
            (
                "git@github.com:owner/repo.git",
                "git@github.com:owner/repo.git",
            ),
            (
                "ssh://git@github.com/owner/repo.git",
                "ssh://git@github.com/owner/repo.git",
            ),
        ] {
            let git_url: GitUrl = url.parse().unwrap();
            assert_eq!(git_url.to_string(), expected);
            assert_eq!(format!("{git_url:?}"), format!("GitUrl({expected})"));
            assert_eq!(git_url.unredacted().to_string(), url);
        }
    }

    /// gix percent-encodes the `"` and writes the query in several pieces.
    #[test]
    fn redacted_query_written_in_pieces() {
        let git_url: GitUrl = "https://example.com/repo?a\"b\"c".parse().unwrap();
        assert_eq!(git_url.to_string(), "https://example.com/repo?<redacted>");
        assert_eq!(
            git_url.unredacted().to_string(),
            "https://example.com/repo?a%22b%22c"
        );
    }

    #[test]
    fn parse_error_hides_userinfo() {
        for (url, expected) in [
            (
                "https://user:secret@exa mple.com/repo.git",
                "https://<redacted>@exa mple.com/repo.git",
            ),
            (
                "https://secret@[::1/repo.git",
                "https://<redacted>@[::1/repo.git",
            ),
            ("ssh://git:secret@github.com", "ssh://<redacted>@github.com"),
            // gix splits the authority at a raw `/` or `#` in the password.
            (
                "https://oauth2:abc/secret@gitlab.com/x.git",
                "https://<redacted>@gitlab.com/x.git",
            ),
            (
                "ssh://git:pa#secret@github.com",
                "ssh://<redacted>@github.com",
            ),
            // SCP-like, with no `scheme://`.
            ("secret@exa mple.com:path", "<redacted>@exa mple.com:path"),
            // The query of a signed URL.
            (
                "https://exa mple.com/repo?sig=secret",
                "https://exa mple.com/repo?<redacted>",
            ),
            (
                "https://user:secret@example.com/repo?sig=secret%zz",
                "https://<redacted>@example.com/repo?<redacted>",
            ),
            (
                "HTTPS://exa mple.com/repo?sig=secret",
                "HTTPS://exa mple.com/repo?<redacted>",
            ),
            // An `@` or `"` in the query.
            (
                "https://exa mple.com/repo?user=a@b.c&sig=secret",
                "https://<redacted>",
            ),
            (
                "https://exa mple.com/repo?a=\"&sig=secret",
                "https://exa mple.com/repo?<redacted>",
            ),
            // The userinfo itself is invalid.
            (
                "https://user:sec ret@example.com/repo.git",
                "https://<redacted>@example.com/repo.git",
            ),
        ] {
            let err = url.parse::<GitUrl>().err().unwrap();
            for msg in [err.to_string(), format!("{err:?}"), format!("{err:#}")] {
                assert!(!msg.contains("secret") && !msg.contains("sec ret"), "{msg}");
                assert!(msg.contains(expected), "{msg}");
            }
        }

        // The git and file protocols never use a user name or password, and
        // gix would put the whole URL in its error.
        for (url, expected) in [
            (
                "git://user:secret@example.com/repo.git",
                "git://<redacted>@example.com/repo.git",
            ),
            (
                "git://secret@example.com/repo.git",
                "git://<redacted>@example.com/repo.git",
            ),
            (
                "file://user:secret@localhost/repo.git",
                "file://<redacted>@localhost/repo.git",
            ),
            // gix parses `user:sec` as the host.
            (
                "file://user:sec/ret@localhost/repo.git",
                "file://<redacted>@localhost/repo.git",
            ),
            ("file://localhost/repo.git", "file://localhost/repo.git"),
        ] {
            let err = url.parse::<GitUrl>().err().unwrap();
            for msg in [err.to_string(), format!("{err:?}"), format!("{err:#}")] {
                assert!(!msg.contains("secret") && !msg.contains("sec/ret"), "{msg}");
                assert!(msg.contains(expected), "{msg}");
            }
        }
        for url in [
            "git://example.com/repo.git",
            "file:///repo.git",
            "file:///a@b/repo.git",
        ] {
            url.parse::<GitUrl>().unwrap();
        }

        // Without userinfo, the error keeps the input as it is.
        let err = "https://exa mple.com/repo.git"
            .parse::<GitUrl>()
            .err()
            .unwrap();
        assert!(err.to_string().contains("https://exa mple.com/repo.git"));
    }
}
