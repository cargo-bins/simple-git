//! Like [`gix::clone`], which only fetches with a transport that gix made:
//! for HTTP(S) that needs the HTTP client of gix to be compiled in, even if an
//! [`HttpClient`] is used.

use std::{fs, num::NonZeroU32, path::Path, sync::Arc};

use gix::{
    bstr::{BStr, BString, ByteSlice},
    create,
    error::{message, ResultExt},
    open, progress,
    protocol::handshake::Ref,
    refs::{
        transaction::{PreviousValue, RefEdit},
        FullName,
    },
    remote::{
        self,
        fetch::{refmap::Source, RefMap, Shallow, Status, Tags},
        Direction,
    },
    worktree::stack::state::attributes,
    NestedProgress, Progress, Repository, ThreadSafeRepository, Url,
};

use crate::{
    http::{connect, HttpClient},
    progress_tracing::TracingProgress,
    resolve_rev, Fetch,
};

/// Removes what was cloned so far, unless the clone succeeded.
struct RemoveOnDrop<'a>(Option<&'a Path>);

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            fs::remove_dir_all(path).ok();
        }
    }
}

pub(crate) fn clone(
    url: &Url,
    path: &Path,
    kind: create::Kind,
    fetch: &Fetch<'_>,
    http_client: Option<Arc<dyn HttpClient>>,
    should_interrupt: &(dyn Fn() -> bool + Sync),
    progress: &mut TracingProgress,
) -> Result<Repository, gix::Error> {
    let mut repo = ThreadSafeRepository::init_opts(
        path,
        kind,
        create::Options {
            destination_must_be_empty: Some(true),
            ..Default::default()
        },
        open::Options::default()
            .permissions(open::Permissions::all())
            // Makes it ignore e.g. `GIT_WORK_TREE`, which a git hook has set for
            // another repository.
            .clone_without_trust(),
    )?
    .to_thread_local();
    // All of `path` is ours, as it had to be empty.
    let mut remove_on_drop = RemoveOnDrop(Some(path));
    repo.committer_or_set_generic_fallback()?;

    let (refspecs, tags, shallow): (&[&str], _, _) = match fetch {
        Fetch::DefaultBranch => (&["HEAD"], Tags::Included, true),
        Fetch::Revision(revision) => (&[revision], Tags::None, true),
        Fetch::Everything(_) => (&[ALL_BRANCHES], Tags::All, false),
    };
    let remote = repo
        .remote_at(url.to_bstring())?
        .with_refspecs(refspecs, Direction::Fetch)?
        .with_fetch_tags(tags);
    let reflog_message = BString::from(format!("clone: from {}", url.to_bstring()));
    let remote::fetch::Outcome {
        ref_map, status, ..
    } = connect(&remote, http_client)?
        .prepare_fetch(&mut *progress, Default::default())?
        .with_write_packed_refs_only(true)
        .with_reflog_message(remote::fetch::RefLogMessage::Override {
            message: reflog_message.clone(),
        })
        .with_shallow(if shallow {
            Shallow::DepthAtRemote(NonZeroU32::new(1).unwrap())
        } else {
            Shallow::NoChange
        })
        .receive(&mut *progress, should_interrupt)?;
    drop(remote);

    let branch = match fetch {
        Fetch::DefaultBranch => set_default_branch(&repo, &ref_map, reflog_message.as_ref())?,
        Fetch::Revision(revision) => {
            let id = ref_map
                .mappings
                .first()
                .and_then(|mapping| mapping.remote.peeled_id())
                .ok_or_else(|| message!("The remote has no {revision}").not_found_error())?;
            let commit = repo.find_object(id)?.peel_to_commit()?.id;
            repo.reference("HEAD", commit, PreviousValue::Any, reflog_message)?;
            None
        }
        Fetch::Everything(rev) => {
            let commit = resolve_rev(&repo, rev)?;
            repo.reference(
                "HEAD",
                commit,
                PreviousValue::Any,
                format!("checkout: moving to {rev}"),
            )?;
            None
        }
    };
    // It kept git from removing the pack before anything referred to it.
    if let Status::Change {
        write_pack_bundle, ..
    } = status
    {
        if let Some(keep) = write_pack_bundle.keep_path {
            fs::remove_file(keep).or_error()?;
        }
    }
    save_remote(&repo, url, fetch, branch.as_ref())?;

    if !repo.is_bare() {
        checkout(&repo, should_interrupt, progress)?;
    }

    remove_on_drop.0 = None;
    Ok(repo)
}

const ALL_BRANCHES: &str = "+refs/heads/*:refs/remotes/origin/*";

fn set_symbolic(
    repo: &Repository,
    name: &str,
    target: FullName,
    reflog_message: &BStr,
) -> Result<(), gix::Error> {
    repo.edit_reference(RefEdit::update(
        FullName::try_from(name).or_error()?,
        target,
        PreviousValue::Any,
        reflog_message,
    ))?;
    Ok(())
}

/// Create the branch that the remote `HEAD` points to, and point `HEAD` to it.
///
/// Returns the branch, none if the remote `HEAD` is detached.
fn set_default_branch(
    repo: &Repository,
    ref_map: &RefMap,
    reflog_message: &BStr,
) -> Result<Option<FullName>, gix::Error> {
    let (branch, commit) = match ref_map.mappings.first().map(|mapping| &mapping.remote) {
        Some(Source::Ref(Ref::Symbolic { target, object, .. })) => (target, Some(*object)),
        Some(Source::Ref(Ref::Unborn { target, .. })) => (target, None),
        Some(source) => {
            if let Some(id) = source.as_id() {
                repo.reference("HEAD", id, PreviousValue::Any, reflog_message)?;
            }
            return Ok(None);
        }
        None => return Ok(None),
    };
    let branch = FullName::try_from(branch.as_bstr()).or_error()?;

    if let Some(commit) = commit {
        repo.reference(branch.as_ref(), commit, PreviousValue::Any, reflog_message)?;
        if !repo.is_bare() {
            let tracking = tracking_branch(&branch);
            repo.reference(
                tracking.as_str(),
                commit,
                PreviousValue::Any,
                reflog_message,
            )?;
            set_symbolic(
                repo,
                "refs/remotes/origin/HEAD",
                FullName::try_from(tracking.as_str()).or_error()?,
                reflog_message,
            )?;
        }
    }
    set_symbolic(repo, "HEAD", branch.clone(), reflog_message)?;
    Ok(Some(branch))
}

fn tracking_branch(branch: &FullName) -> String {
    format!("refs/remotes/origin/{}", branch.shorten())
}

/// Save `url` as `origin`, for git.
fn save_remote(
    repo: &Repository,
    url: &Url,
    fetch: &Fetch<'_>,
    branch: Option<&FullName>,
) -> Result<(), gix::Error> {
    let mut config = repo.config_file_mut(repo.common_dir().join("config"))?;
    let mut remote = repo.remote_at(url.to_bstring())?;
    if !repo.is_bare() {
        if let Some(branch) = branch {
            let refspec = format!("+{}:{}", branch.as_bstr(), tracking_branch(branch));
            remote = remote.with_refspecs(Some(refspec.as_str()), Direction::Fetch)?;
            let name = branch.shorten();
            let mut section = config.new_section("branch", name.to_str_lossy().as_ref())?;
            section.push("remote", "origin")?;
            section.push("merge", branch.as_bstr())?;
        } else if let Fetch::Everything(_) = fetch {
            remote = remote.with_refspecs(Some(ALL_BRANCHES), Direction::Fetch)?;
        }
    }
    remote.save_as_to("origin", &mut config)?;
    config.commit()
}

fn checkout(
    repo: &Repository,
    should_interrupt: &(dyn Fn() -> bool + Sync),
    progress: &mut TracingProgress,
) -> Result<(), gix::Error> {
    if repo.head()?.is_unborn() {
        return Ok(());
    }

    let mut index = repo.index_from_tree(&repo.head_tree_id()?)?;
    let mut options = repo.checkout_options(attributes::Source::IdMapping)?;
    options.destination_is_initially_empty = true;
    let mut files = progress.add_child("checkout");
    files.init(Some(index.entries().len()), progress::count("files"));
    let mut bytes = progress.add_child("writing");
    bytes.init(None, progress::bytes());

    gix::worktree::state::checkout(
        &mut index,
        repo.workdir().expect("not bare"),
        repo.objects.clone().into_arc().or_error()?,
        &files,
        &bytes,
        should_interrupt,
        options,
    )?;
    // It returns what it has checked out so far when interrupted.
    if should_interrupt() {
        return Err(message("The checkout was cancelled").cancelled_error());
    }
    index.write(Default::default(), Default::default(), None)?;
    Ok(())
}
