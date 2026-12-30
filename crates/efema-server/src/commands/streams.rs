use std::path::Path;

use anyhow::{Context, Result, bail};
use efema_server::store::{Store, StreamSummary};

use crate::cli::{StreamPath, StreamsAction, StreamsArgs};
use crate::commands::table::{print_table, size, timestamp};

/// Lists what the relay keeps, the way the relay sees it: names, positions,
/// epochs, sizes and hashes. There is no flag to show contents, and there will
/// not be one - an entry is opaque to the relay, and so to its listing.
pub fn run(args: StreamsArgs) -> Result<()> {
    match (args.action, args.stream) {
        (Some(StreamsAction::Remove { stream, yes, data }), _) => remove(&data.dir()?, &stream, yes),
        (None, Some(stream)) => list_entries(&look(&args.data.dir()?)?, &stream),
        (None, None) => list_streams(&look(&args.data.dir()?)?),
    }
}

/// Opens the relay in `dir` to look at it, and at nothing else.
fn look(dir: &Path) -> Result<Store> {
    Store::open_read_only(dir).with_context(|| format!("cannot read the relay in {}", dir.display()))
}

fn find(store: &Store, stream: &StreamPath) -> Result<StreamSummary> {
    match store.stream(&stream.space, &stream.name).context("cannot look for the stream")? {
        Some(found) => Ok(found),
        None => bail!("there is no stream {stream}"),
    }
}

/// Removes a stream, once the operator has seen what goes with it. What was
/// looked at is what is removed: a stream that was started over in between
/// has another identity, and stays.
fn remove(dir: &Path, stream: &StreamPath, yes: bool) -> Result<()> {
    let found = find(&look(dir)?, stream)?;
    let entries = if found.head == 1 { "entry" } else { "entries" };
    let what = format!("{stream} (id {}, {} {entries}, {})", &found.id.to_string()[..8], found.head, size(found.bytes));
    if !yes {
        bail!(
            "nothing is removed yet: {what}, last written {} UTC, would be gone for good. \
             Its devices keep what they have read and lose what they have not. \
             To remove it, run this again with --yes",
            timestamp(found.updated_at)
        );
    }
    let store = Store::open(dir).with_context(|| format!("cannot open the relay in {}", dir.display()))?;
    if !store.remove(&stream.space, &stream.name, found.id).context("cannot remove the stream")? {
        bail!("{stream} is not the stream it was a moment ago; look at it again");
    }
    println!("Removed {what}.");
    Ok(())
}

fn list_streams(store: &Store) -> Result<()> {
    let streams = store.streams().context("cannot list the streams")?;
    if streams.is_empty() {
        println!("No streams yet.");
        return Ok(());
    }
    let rows: Vec<[String; 6]> = streams
        .iter()
        .map(|s| {
            [
                format!("{}/{}", s.space, s.name),
                s.id.to_string()[..8].to_owned(),
                s.epoch.to_string(),
                s.head.to_string(),
                size(s.bytes),
                timestamp(s.updated_at),
            ]
        })
        .collect();
    print_table(["STREAM", "ID", "EPOCH", "ENTRIES", "SIZE", "UPDATED (UTC)"], &rows, &[3, 4]);
    Ok(())
}

fn list_entries(store: &Store, stream: &StreamPath) -> Result<()> {
    let Some(entries) = store.entries(&stream.space, &stream.name).context("cannot list the entries")? else {
        bail!("there is no stream {stream}");
    };
    let rows: Vec<[String; 4]> =
        entries.iter().map(|e| [e.seq.to_string(), e.epoch.to_string(), size(e.size), e.hash.short()]).collect();
    print_table(["SEQ", "EPOCH", "SIZE", "HASH"], &rows, &[0, 2]);
    Ok(())
}
