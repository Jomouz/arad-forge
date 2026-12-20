// SPDX-License-Identifier: GPL-3.0-only
//! One serial worker per workbench. Only the latest request can wait behind
//! an in-flight archive open; heavy archive handles never go to the UI.

use super::{
    archive::{self, Report},
    lines::{self, Diff},
};
use crate::core::{
    archive::{DecompileMode, Source},
    text::EncodingChoice,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard, TryLockError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

#[derive(Default)]
pub(super) struct Progress {
    cancelled: AtomicBool,
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

impl Progress {
    pub fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err("已取消对比".into())
        } else {
            Ok(())
        }
    }

    // A search or save may already own the source. Remain cancellable while
    // waiting, and never hold this lock while opening or reading the other PVF.
    pub fn lock<'a>(
        &self,
        source: &'a RwLock<Source>,
    ) -> Result<RwLockReadGuard<'a, Source>, String> {
        loop {
            self.check()?;
            match source.try_read() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
                Err(TryLockError::Poisoned(_)) => return Err("当前封包不可用，请重新打开".into()),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Format {
    pub encoding: EncodingChoice,
    pub mode: DecompileMode,
    pub links: bool,
}

pub(super) enum Reference {
    Original,
    External(PathBuf),
    Entry(String),
}

pub(super) enum Request {
    Scan(Option<PathBuf>),
    Preview(String),
    File {
        path: String,
        reference: Reference,
        draft: Option<String>,
    },
}

pub(super) enum Output {
    List(Report),
    Lines(Diff),
}

type Reply = Result<Output, String>;
struct Job {
    source: Arc<RwLock<Source>>,
    format: Format,
    request: Request,
    progress: Arc<Progress>,
    reply: mpsc::Sender<Reply>,
}

impl Job {
    fn run(&self, baseline: &mut Option<Source>) -> Reply {
        let p = &self.progress;
        p.check()?;
        let open = |path: Option<&PathBuf>| {
            let path = match path {
                Some(path) => path.clone(),
                None => p
                    .lock(&self.source)?
                    .source_path()
                    .cloned()
                    .ok_or("当前封包没有磁盘原稿，请另选基准")?,
            };
            let src = Source::open(&path, self.format.encoding)?;
            p.check()?;
            if matches!(src, Source::Npk(_)) {
                return Err("请选择 PVF 封包，不支持 NPK".to_owned());
            }
            Ok(src)
        };
        let current = |path| archive::current_text(&self.source, path, self.format, p);
        let (old, new) = match &self.request {
            Request::Scan(path) => {
                *baseline = None;
                let base = open(path.as_ref())?;
                let report = archive::scan(&base, &self.source, p)?;
                p.check()?;
                *baseline = Some(base);
                return Ok(Output::List(report));
            }
            Request::Preview(path) => {
                let base = baseline.as_ref().ok_or("请重新对比封包")?;
                (
                    archive::base_text(base, path, self.format, p)?,
                    current(path)?,
                )
            }
            Request::File {
                path,
                reference,
                draft,
            } => {
                *baseline = None;
                let old = match reference {
                    Reference::Original => archive::base_text(&open(None)?, path, self.format, p)?,
                    Reference::Entry(other) => Some(current(other)?.ok_or("找不到指定的包内文件")?),
                    Reference::External(file) => {
                        Some(archive::external_text(file, path, &self.source, p)?)
                    }
                };
                let new = match draft {
                    Some(text) => text.clone(),
                    None => current(path)?.ok_or("当前条目不存在")?,
                };
                (old, Some(new))
            }
        };
        let missing = (old.is_none(), new.is_none());
        let mut diff = lines::compare(old.unwrap_or_default(), new.unwrap_or_default(), p)?;
        diff.missing_old = missing.0;
        diff.missing_new = missing.1;
        Ok(Output::Lines(diff))
    }
}

struct Active {
    progress: Arc<Progress>,
    reply: mpsc::Receiver<Reply>,
}

impl Drop for Active {
    fn drop(&mut self) {
        self.progress.cancelled.store(true, Ordering::Relaxed);
    }
}

enum Message {
    Release,
    Run(Job),
}

pub(super) struct Worker {
    mailbox: Arc<Mutex<Option<Message>>>,
    wake: mpsc::SyncSender<()>,
    active: Option<Active>,
}

impl Worker {
    pub fn new() -> Result<Self, String> {
        let (wake, rx) = mpsc::sync_channel(1);
        let mailbox = Arc::new(Mutex::new(None));
        let queue = Arc::clone(&mailbox);
        std::thread::Builder::new()
            .name("pvf-compare".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let mut baseline = None;
                while rx.recv().is_ok() {
                    // Never do I/O, decoding or even dropping a Source under this lock.
                    let message = queue.lock().unwrap().take();
                    match message {
                        None => continue,
                        Some(Message::Release) => baseline = None,
                        Some(Message::Run(job)) => {
                            let outcome =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    job.run(&mut baseline)
                                }))
                                .unwrap_or_else(|_| Err("无法解析对比内容".into()));
                            let _ = job.reply.send(outcome);
                        }
                    }
                }
            })
            .map_err(|e| format!("无法启动对比任务：{e}"))?;
        Ok(Self {
            mailbox,
            wake,
            active: None,
        })
    }

    fn post(&self, msg: Message) {
        let previous = self.mailbox.lock().unwrap().replace(msg);
        drop(previous);
        // A full channel means a wake-up is already pending.
        let _ = self.wake.try_send(());
    }

    pub fn start(&mut self, source: Arc<RwLock<Source>>, format: Format, request: Request) {
        let progress = Arc::new(Progress::default());
        let (reply, receiver) = mpsc::channel();
        self.active = Some(Active {
            progress: progress.clone(),
            reply: receiver,
        });
        self.post(Message::Run(Job {
            source,
            format,
            request,
            progress,
            reply,
        }));
    }

    pub fn cancel(&mut self, release: bool) {
        self.active = None;
        if release {
            self.post(Message::Release);
        }
    }

    pub fn progress(&self) -> Option<&Progress> {
        Some(&self.active.as_ref()?.progress)
    }

    pub fn poll(&mut self) -> Option<Reply> {
        let result = match self.active.as_ref()?.reply.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("后台对比任务已退出".into()),
        };
        self.active = None;
        Some(result)
    }
}
