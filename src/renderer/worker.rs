use super::{Assets, Frame, FrameStats, Matrix, Renderer, invalid};
use crate::executor::{Executor, WorkTotals};
use std::io;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{Builder, JoinHandle};
use windows::core::Result;

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub submitted: u64,
    pub replaced: u64,
    pub rendered: u64,
    pub preparation: WorkTotals,
    pub hierarchical_frames: u64,
    pub depth_candidates: u64,
    pub sampled_candidates: u64,
    pub sampled_hidden: u64,
    pub depth_error: Option<i32>,
    pub ambient_frames: u64,
    pub late_frames: u64,
    pub output_busy: u64,
    pub completed: u64,
    pub latest: Option<Result<FrameStats>>,
}
#[derive(Default)]
struct View {
    projection: Option<Matrix>,
    sample: Option<super::camera::Sample>,
}

enum Job {
    Draw(u64, Frame, View),
    Reset([u32; 2], u32, bool, mpsc::Sender<Result<()>>),
}
#[derive(Default)]
struct Queue {
    pending: Option<Job>,
    stop: bool,
    progress: Progress,
}
#[derive(Default)]
struct Mailbox {
    queue: Mutex<Queue>,
    wake: Condvar,
}

#[cfg(target_arch = "x86")]
pub(super) struct Observer(std::sync::Weak<Mailbox>);

#[cfg(target_arch = "x86")]
impl Observer {
    pub fn snapshot(&self) -> Option<(bool, Progress)> {
        let inbox = self.0.upgrade()?;
        let queue = inbox.queue.lock().ok()?;
        Some((queue.stop, queue.progress.clone()))
    }
}
impl Mailbox {
    fn submit(&self, frame: Frame, view: View) -> Result<u64> {
        let mut q = self.queue.lock().unwrap();
        if q.stop {
            return Err(invalid("render worker stopped"));
        }
        if matches!(q.pending, Some(Job::Reset(..))) {
            return Err(invalid("window reset pending"));
        }
        q.progress.submitted += 1;
        let serial = q.progress.submitted;
        let stale = q.pending.replace(Job::Draw(serial, frame, view));
        q.progress.replaced += u64::from(stale.is_some());
        drop(q);
        self.wake.notify_one();
        // Destruction may release GPU resources. Keep it outside the lock.
        drop(stale);
        Ok(serial)
    }
    fn receive(&self) -> Option<Job> {
        let mut q = self.queue.lock().unwrap();
        while q.pending.is_none() && !q.stop {
            q = self.wake.wait(q).unwrap();
        }
        q.pending.take()
    }
    fn close(&self) {
        self.queue.lock().unwrap().stop = true;
        self.wake.notify_one();
    }
}

/// A producer can replace only the waiting frame. Once acquired, a snapshot
/// belongs exclusively to the render thread until draw and presentation finish.
pub struct RenderWorker {
    inbox: Arc<Mailbox>,
    thread: Option<JoinHandle<Renderer>>,
    assets: Assets,
}
impl RenderWorker {
    #[cfg(target_arch = "x86")]
    pub(super) fn observer(&self) -> Observer {
        Observer(Arc::downgrade(&self.inbox))
    }
    pub fn spawn(mut renderer: Renderer, pool: Arc<Executor>) -> io::Result<Self> {
        let inbox = Arc::new(Mailbox::default());
        let receiver = inbox.clone();
        let assets = renderer.assets();
        let thread = Builder::new().name("samp-render".into()).spawn(move || {
            while let Some(job) = receiver.receive() {
                let (id, frame, view) = match job {
                    Job::Draw(id, frame, view) => (id, frame, view),
                    Job::Reset(size, samples, vsync, reply) => {
                        let _ = reply.send(renderer.reset_display(size, samples, vsync));
                        continue;
                    }
                };
                let mut busy = false;
                let result = renderer
                    .draw_with_camera(
                        &frame,
                        &pool,
                        view.projection.as_ref(),
                        view.sample.as_ref(),
                    )
                    .and_then(|stats| {
                        if renderer.display.is_some() {
                            renderer.present()?;
                        } else if renderer.publisher.is_some() {
                            busy = renderer.publish()?.is_none();
                        }
                        Ok(stats)
                    });
                let mut queue = receiver.queue.lock().unwrap();
                queue.progress.completed = id;
                queue.progress.depth_error = renderer.occlusion_error().map(|e| e.code().0);
                queue.progress.output_busy += u64::from(busy);
                queue.progress.rendered += u64::from(result.is_ok());
                if let Ok(stats) = &result {
                    queue.progress.preparation.add(stats.preparation);
                    queue.progress.ambient_frames += u64::from(stats.ambient_occlusion);
                    queue.progress.late_frames += u64::from(stats.late_camera);
                    queue.progress.hierarchical_frames += u64::from(stats.occlusion_tests != 0);
                    queue.progress.depth_candidates += stats.occlusion_tests as u64;
                    if let Some(sample) = stats.occlusion_sample {
                        queue.progress.sampled_candidates += u64::from(sample.tested);
                        queue.progress.sampled_hidden +=
                            u64::from(sample.tested.saturating_sub(sample.visible));
                    }
                }
                if result.is_err() {
                    queue.stop = true;
                    let stale = queue.pending.take();
                    queue.progress.latest = Some(result);
                    drop(queue);
                    drop(stale);
                    break;
                }
                queue.progress.latest = Some(result);
            }
            renderer
        })?;
        Ok(Self {
            inbox,
            thread: Some(thread),
            assets,
        })
    }

    pub fn assets(&self) -> Assets {
        self.assets.clone()
    }

    // The D3D9 owner waits for the last submitted frame before a native Reset.
    // Resize DXGI on its own thread while the owner services window messages.
    pub(super) fn reset_display(
        &self,
        size: [u32; 2],
        samples: u32,
        vsync: bool,
    ) -> Result<mpsc::Receiver<Result<()>>> {
        let (send, receive) = mpsc::channel();
        let mut q = self.inbox.queue.lock().unwrap();
        if q.stop
            || q.pending.is_some()
            || q.progress.submitted != q.progress.completed
            || self.is_finished()
        {
            return Err(invalid("reset requires an idle render worker"));
        }
        q.pending = Some(Job::Reset(size, samples, vsync, send));
        drop(q);
        self.inbox.wake.notify_one();
        Ok(receive)
    }

    pub fn submit(&self, frame: Frame) -> Result<u64> {
        self.submit_with_projection(frame, None)
    }
    pub fn submit_with_projection(&self, frame: Frame, projection: Option<Matrix>) -> Result<u64> {
        self.submit_with_camera(frame, projection, None)
    }
    pub fn submit_with_camera(
        &self,
        frame: Frame,
        projection: Option<Matrix>,
        sample: Option<super::camera::Sample>,
    ) -> Result<u64> {
        if self.is_finished() {
            return Err(invalid("render worker exited"));
        }
        self.inbox.submit(frame, View { projection, sample })
    }
    pub fn progress(&self) -> Progress {
        self.inbox.queue.lock().unwrap().progress.clone()
    }
    /// Stop accepting work, render the newest pending frame and leave the device intact.
    pub fn close(&self) {
        self.inbox.close();
    }
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    /// For a windowed renderer, pump messages until is_finished before joining.
    pub fn join(mut self) -> io::Result<(Renderer, Progress)> {
        self.close();
        let renderer = self
            .thread
            .take()
            .unwrap()
            .join()
            .map_err(|_| io::Error::other("render thread failed"))?;
        Ok((renderer, self.progress()))
    }
}
impl Drop for RenderWorker {
    fn drop(&mut self) {
        // DXGI may be waiting for this thread to process window messages.
        // Never block a window procedure on a render thread.
        self.close();
    }
}

#[test]
fn pending_frames_are_bounded_and_close_drains_last() {
    let inbox = Mailbox::default();
    for _ in 0..100 {
        inbox.submit(Frame::default(), View::default()).unwrap();
    }
    inbox.close();
    assert!(inbox.submit(Frame::default(), View::default()).is_err());
    assert!(matches!(inbox.receive(), Some(Job::Draw(100, ..))));
    assert!(inbox.receive().is_none());
    assert_eq!(inbox.queue.lock().unwrap().progress.replaced, 99);
}
