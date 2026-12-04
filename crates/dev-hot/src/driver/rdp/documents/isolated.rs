//! The add-on's isolated worlds: their content scripts are swapped in place, and run again after a
//! background swap, in the sandbox each one runs in. A handover is two steps around the page's own
//! world: [`Handover::start`] releases the old copies and removes what they left, then
//! [`Handover::finish`] runs the new ones.

mod hook;
mod processes;

pub(in crate::driver::rdp) use self::hook::EXECUTED_KEY;

use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::join_all;

use self::hook::{mark_expression, marks_of, Marks};
use self::processes::{ContentProcess, Frame, Job, Source};
use crate::continuity::swap::SwapOrder;
use crate::driver::ledger;
use crate::driver::rdp::wire::connection::Connection;
use crate::error::Result;
use crate::extension::content_scripts::FrameUrl;
use crate::extension::refresh::{PageRefresh, Script};

/// The hook the content processes run now, shared by every clone of a client.
#[derive(Debug, Clone, Default)]
pub(in crate::driver::rdp) struct Hooked(Arc<Mutex<Option<String>>>);

impl Hooked {
    /// Has the content processes hold the hook of `refresh`, loading it only when the scripts it
    /// marks changed. `is_forced` loads it anyway, as before an install.
    pub(in crate::driver::rdp) async fn load(
        &self,
        connection: &Connection,
        refresh: &PageRefresh,
        is_forced: bool,
    ) -> Result<()> {
        let marks = mark_expression(&marks_of(refresh))?;
        let loaded = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let is_current = loaded().as_ref() == Some(&marks);
        let is_kept = is_current && !is_forced;
        if is_kept {
            return Ok(());
        }
        hook::load(connection, refresh).await?;
        *loaded() = Some(marks);
        Ok(())
    }
}

/// One frame's old and new copies.
struct Turn<'refresh> {
    index: usize,
    is_top: bool,
    scripts: Vec<&'refresh Script>,
}

/// What the frames that lack the build are handed, by content process.
pub(in crate::driver::rdp) struct Handover<'refresh> {
    refresh: &'refresh PageRefresh,
    marks: Marks<'refresh>,
    processes: Vec<(ContentProcess, Vec<Turn<'refresh>>)>,
}

/// The scripts `frame` is to be handed: those it has an older text of, and those that run again.
fn wanted<'refresh>(
    refresh: &'refresh PageRefresh,
    marks: &Marks<'_>,
    frame: &Frame,
) -> Vec<&'refresh Script> {
    let url = FrameUrl {
        url: &frame.url,
        parent_url: frame.parent_url.as_deref(),
        is_top: frame.is_top,
    };
    let in_frame = refresh.frame_scripts(url, None).isolated;
    refresh
        .isolated_scripts
        .iter()
        .filter(|script| {
            let file = script.file.as_str();
            let is_old = frame.marks.get(file) != marks.get(file);
            let is_due = is_old || refresh.rerun_files.contains(file);
            let is_swapped = !refresh.swap.is_reloaded_for(file);
            is_due && is_swapped && in_frame.contains(&file)
        })
        .collect()
}

/// The sources every frame's jobs name by index, each sent once.
#[derive(Default)]
struct Sources(Vec<Source>);

impl Sources {
    fn add(&mut self, name: &str, code: String) -> usize {
        let known = self
            .0
            .iter()
            .position(|source| source.name == name && source.code == code);
        known.unwrap_or_else(|| {
            self.0.push(Source {
                name: name.to_owned(),
                code,
            });
            self.0.len() - 1
        })
    }

    fn ledger(&mut self, code: String) -> usize {
        self.add(ledger::LEDGER_URL, code)
    }

    /// Releases the copies the ledger knows of each script, all of them or all but the new one.
    fn releases(&mut self, scripts: &[&Script], is_new_kept: bool) -> Result<Vec<usize>> {
        scripts
            .iter()
            .map(|script| {
                let keep = is_new_kept.then_some(script.copy.as_str());
                Ok(self.ledger(ledger::release(Some(&script.file), keep)?))
            })
            .collect()
    }
}

impl<'refresh> Handover<'refresh> {
    /// Finds the frames lacking `refresh`, and readies them: their old copies are released, unless
    /// the new ones run first, and leftover elements removed.
    pub(in crate::driver::rdp) async fn start(
        connection: &Connection,
        refresh: &'refresh PageRefresh,
    ) -> Result<Self> {
        let marks = marks_of(refresh);
        let listed = processes::list(connection).await?;
        let processes = listed
            .into_iter()
            .filter_map(|process| {
                let turns: Vec<Turn> = process
                    .frames
                    .iter()
                    .map(|frame| Turn {
                        index: frame.index,
                        is_top: frame.is_top,
                        scripts: wanted(refresh, &marks, frame),
                    })
                    .filter(|turn| !turn.scripts.is_empty())
                    .collect();
                (!turns.is_empty()).then_some((process, turns))
            })
            .collect();
        let handover = Self {
            refresh,
            marks,
            processes,
        };
        let is_released_first = refresh.swap.order == SwapOrder::OldFirst;
        let cleanup = ledger::cleanup(&refresh.swap.cleanup_selectors)?;
        handover
            .run(connection, |turn, sources| {
                let mut steps = if is_released_first {
                    sources.releases(&turn.scripts, false)?
                } else {
                    Vec::new()
                };
                if let Some(cleanup) = &cleanup {
                    steps.push(sources.ledger(cleanup.clone()));
                }
                Ok(steps)
            })
            .await?;
        Ok(handover)
    }

    /// Runs the new copies, releases the old ones when they were kept for it, replays the events
    /// the copies wait for and marks the frames. Returns how many top frames were handed some.
    pub(in crate::driver::rdp) async fn finish(self, connection: &Connection) -> Result<usize> {
        let swap = &self.refresh.swap;
        let is_new_first = swap.order == SwapOrder::NewFirst;
        self.run(connection, |turn, sources| {
            let mut steps = Vec::new();
            for script in &turn.scripts {
                steps.push(sources.ledger(ledger::begin(&script.copy)?));
                steps.push(sources.add(&script.copy, script.source.to_string()));
            }
            if is_new_first {
                steps.extend(sources.releases(&turn.scripts, true)?);
            }
            for script in &turn.scripts {
                for event in swap.replays_of(&script.file) {
                    steps.push(sources.ledger(ledger::replay(&script.copy, event)?));
                }
            }
            steps.push(sources.ledger(mark_expression(&self.marks)?));
            Ok(steps)
        })
        .await?;
        let turns = self.processes.iter().flat_map(|(_process, turns)| turns);
        Ok(turns.filter(|turn| turn.is_top).count())
    }

    /// Runs the steps `steps_of` names for each frame, every process at once.
    async fn run(
        &self,
        connection: &Connection,
        steps_of: impl Fn(&Turn<'refresh>, &mut Sources) -> Result<Vec<usize>>,
    ) -> Result<()> {
        let mut runs = Vec::with_capacity(self.processes.len());
        for (process, turns) in &self.processes {
            let mut sources = Sources::default();
            let jobs = turns
                .iter()
                .map(|turn| {
                    Ok(Job {
                        index: turn.index,
                        steps: steps_of(turn, &mut sources)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            runs.push((process, sources, jobs));
        }
        let running = runs
            .iter()
            .map(|(process, sources, jobs)| process.run(connection, &sources.0, jobs));
        for outcome in join_all(running).await {
            if let Err(error) = outcome {
                tracing::warn!("content scripts of a process were not swapped: {error}");
            }
        }
        Ok(())
    }
}
