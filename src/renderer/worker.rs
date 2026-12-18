mod pacer;
use super::{Assets, Frame, FrameStats, Matrix, Renderer, invalid};
use crate::executor::{Executor, WorkTotals};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::Result;

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub submitted: u64,
    pub replaced: u64,
    pub rendered: u64,
    /// Completed render passes, counting a joint camera and motion refresh once.
    pub passes: u64,
    pub frame_limit: u32,
    pub texture_passes: u64,
    pub texture_draws: u64,
    pub colour_copies: u64,
    pub preparation: WorkTotals,
    pub joints: WorkTotals,
    pub hierarchical_frames: u64,
    pub depth_candidates: u64,
    pub sampled_candidates: u64,
    pub sampled_hidden: u64,
    pub depth_error: Option<i32>,
    pub ambient_frames: u64,
    pub late_frames: u64,
    pub camera_redraws: u64,
    pub motion_redraws: u64,
    pub output_busy: u64,
    pub completed: u64,
    pub latest: Option<Result<FrameStats>>,
}
pub(super) struct TexturePass {
    pub target: super::Target,
    pub frame: Frame,
}

impl TexturePass {
    fn render(mut self, renderer: &mut Renderer, pool: &Executor) -> Result<FrameStats> {
        // A single immediate context owns these attachments. An old pending
        // scene can be replaced without ever executing its dependent passes.
        std::mem::swap(&mut self.target, &mut renderer.target);
        let previous = std::mem::take(&mut renderer.occlusion);
        renderer.occlusion.mode = super::Occlusion::Off;
        let result = renderer.draw(&self.frame, pool);
        renderer.occlusion = previous;
        std::mem::swap(&mut self.target, &mut renderer.target);
        result
    }
}

#[derive(Default)]
struct View {
    textures: Vec<TexturePass>,
    copies: Vec<super::blit::Transfer>,
    projection: Option<Matrix>,
    sample: Option<super::camera::Sample>,
    motion: Option<super::motion::Motion>,
    camera_refresh: bool,
}

#[expect(
    clippy::large_enum_variant,
    reason = "one pending job per worker avoids a heap allocation per frame"
)]
enum Job {
    Draw(u64, Frame, View),
    Refresh,
    Discard,
    Reset([u32; 2], u32, bool, mpsc::Sender<Result<()>>),
}

struct Follow {
    serial: u64,
    requested: bool,
    animating: bool,
    next: Instant,
    interval: Duration,
}

struct Snapshot {
    id: u64,
    frame: Frame,
    view: View,
    correction: Option<Matrix>,
}

#[derive(Default)]
struct Queue {
    pending: Option<Job>,
    follow: Option<Follow>,
    redrawing: bool,
    period: Option<Duration>,
    earliest: Option<Instant>,
    draining: bool,
    stop: bool,
    progress: Progress,
}
#[derive(Default)]
pub(super) struct Mailbox {
    queue: Mutex<Queue>,
    wake: Condvar,
    pacer: std::sync::OnceLock<Option<pacer::Pacer>>,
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
    fn notify(&self) {
        self.wake.notify_one();
        if let Some(Some(timer)) = self.pacer.get() {
            timer.interrupt();
        }
    }

    pub(super) fn motion(&self) {
        let Ok(mut q) = self.queue.lock() else { return };
        if let Some(follow) = &mut q.follow
            && !follow.requested
        {
            follow.requested = true;
            drop(q);
            self.notify();
        }
    }

    fn submit(self: &Arc<Self>, frame: Frame, mut view: View) -> Result<u64> {
        let mut q = self.queue.lock().unwrap();
        if q.stop {
            return Err(invalid("render worker stopped"));
        }
        if matches!(q.pending, Some(Job::Reset(..))) {
            return Err(invalid("window reset pending"));
        }
        let camera_rate = view
            .sample
            .as_ref()
            .zip(view.projection.as_ref())
            .and_then(|(sample, _)| sample.listen(self));
        view.camera_refresh = camera_rate.is_some();
        if let Some(rate) = camera_rate {
            view.motion = view.motion.filter(|m| m.compatible_rate(rate));
        }
        let interval = camera_rate
            .into_iter()
            .chain(view.motion.as_ref().map(|m| m.interval))
            .max();
        q.progress.submitted += 1;
        let serial = q.progress.submitted;
        q.follow = interval.map(|interval| Follow {
            serial,
            requested: false,
            animating: false,
            next: Instant::now(),
            interval,
        });
        let stale = q.pending.replace(Job::Draw(serial, frame, view));
        q.progress.replaced += u64::from(stale.is_some());
        drop(q);
        // A replacement cannot advance the output deadline. The first
        // submission has already signalled the waiting thread.
        if stale.is_none() {
            self.notify();
        }
        // Destruction may release GPU resources. Keep it outside the lock.
        drop(stale);
        Ok(serial)
    }
    fn wait_until<'a>(
        &'a self,
        q: MutexGuard<'a, Queue>,
        delay: Duration,
    ) -> MutexGuard<'a, Queue> {
        if let Some(timer) = self.pacer.get_or_init(pacer::Pacer::new)
            && timer.arm(delay)
        {
            drop(q);
            timer.wait();
            self.queue.lock().unwrap()
        } else {
            self.wake.wait_timeout(q, delay).unwrap().0
        }
    }

    fn receive(&self, expires: Option<Instant>) -> Option<Job> {
        let mut q = self.queue.lock().unwrap();
        loop {
            if !q.stop
                && !q.draining
                && matches!(q.pending, Some(Job::Draw(..)))
                && let Some(earliest) = q.earliest
                && let Some(delay) = earliest.checked_duration_since(Instant::now())
                && !delay.is_zero()
            {
                // Leave the pending frame replaceable until drawing can start.
                q = self.wait_until(q, delay);
                continue;
            }
            if q.pending.is_some() || q.stop {
                q.draining = false;
                return q.pending.take();
            }
            // Finish interpolating at the exact current pose even if the
            // last camera sample expires, then release the retained scene.
            if let Some(expiry) = expires
                && q.follow
                    .as_ref()
                    .is_none_or(|f| !f.animating && Instant::now() >= expiry)
            {
                q.follow = None;
                return Some(Job::Discard);
            }
            let earliest = q.earliest;
            if let Some(follow) = &mut q.follow
                && (follow.requested || follow.animating)
            {
                let next = earliest.map_or(follow.next, |time| time.max(follow.next));
                if !follow.animating && expires.is_some_and(|end| next >= end) {
                    q.follow = None;
                    return Some(Job::Discard);
                }
                let delay = next.saturating_duration_since(Instant::now());
                if delay.is_zero() {
                    follow.requested = false;
                    q.redrawing = true;
                    return Some(Job::Refresh);
                }
                q = self.wait_until(q, delay);
                continue;
            }
            q = if let Some(end) = expires {
                self.wake
                    .wait_timeout(q, end.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .0
            } else {
                self.wake.wait(q).unwrap()
            };
        }
    }
    fn close(&self) {
        let mut q = self.queue.lock().unwrap();
        q.stop = true;
        q.follow = None;
        drop(q);
        self.notify();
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
            let mut retained: Option<Snapshot> = None;
            while let Some(job) = receiver.receive(retained.as_ref().map(|s| {
                s.view
                    .sample
                    .as_ref()
                    .map_or_else(Instant::now, |s| s.expires())
            })) {
                let redraw = matches!(job, Job::Refresh);
                let mut snapshot = match job {
                    Job::Draw(id, frame, view) => {
                        retained = None;
                        Snapshot {
                            id,
                            frame,
                            view,
                            correction: None,
                        }
                    }
                    Job::Refresh => {
                        let Some(saved) = retained.take() else {
                            let mut queue = receiver.queue.lock().unwrap();
                            queue.redrawing = false;
                            continue;
                        };
                        saved
                    }
                    Job::Discard => {
                        retained = None;
                        continue;
                    }
                    Job::Reset(size, samples, vsync, reply) => {
                        retained = None;
                        let _ = reply.send(renderer.reset_display(size, samples, vsync));
                        continue;
                    }
                };
                let start = Instant::now();
                let id = snapshot.id;
                let mut texture_draws = 0;
                let texture_passes = snapshot.view.textures.len();
                let mut prep = crate::executor::Report::default();
                // Refreshes use the completed textures. Sample the camera
                // only after the dependent work, immediately before the scene.
                let ready = snapshot.view.textures.drain(..).try_for_each(|pass| {
                    let stats = pass.render(&mut renderer, &pool)?;
                    prep.merge(stats.preparation);
                    texture_draws += stats.draws;
                    Ok::<_, windows::core::Error>(())
                });
                let view = &snapshot.view;
                let step = view.motion.as_ref().and_then(|m| m.step(start));
                let interpolating = step.is_some();
                let motion_redraw = redraw && view.motion.is_some();
                let update = view
                    .sample
                    .as_ref()
                    .zip(view.projection.as_ref())
                    .and_then(|(s, p)| s.update(p));
                let correction = if redraw && !view.camera_refresh && update.is_some() {
                    snapshot.correction
                } else {
                    update.as_ref().and_then(|u| u.correction)
                };
                let camera_redraw = redraw
                    && view.camera_refresh
                    && update.is_some()
                    && snapshot.correction != correction;
                if redraw && !motion_redraw && !camera_redraw {
                    let mut q = receiver.queue.lock().unwrap();
                    q.redrawing = false;
                    if q.follow.as_ref().is_some_and(|f| f.serial == id) {
                        if update.is_some() {
                            retained = Some(snapshot);
                        } else {
                            q.follow = None;
                        }
                    }
                    continue;
                }
                snapshot.correction = correction;
                let mut busy = false;
                let result = ready
                    .and_then(|()| {
                        renderer.draw_composite(
                            &snapshot.frame,
                            &pool,
                            view.projection.as_ref(),
                            correction.as_ref(),
                            step,
                            &view.copies,
                        )
                    })
                    .and_then(|stats| {
                        if renderer.display.is_some() {
                            renderer.present()?;
                        } else if renderer.publisher.is_some() {
                            busy = renderer.publish()?.is_none();
                        }
                        Ok(stats)
                    });
                let mut queue = receiver.queue.lock().unwrap();
                queue.redrawing = false;
                queue.progress.completed = id;
                queue.progress.depth_error = renderer.occlusion_error().map(|e| e.code().0);
                queue.progress.output_busy += u64::from(busy);
                if let Ok(stats) = &result {
                    queue.progress.texture_passes += texture_passes as u64;
                    queue.progress.texture_draws += texture_draws as u64;
                    queue.progress.colour_copies += stats.colour_copies as u64;
                    queue.progress.preparation.add(prep);
                    queue.earliest = queue.period.map(|period| start + period);
                    queue.progress.passes += 1;
                    queue.progress.rendered += u64::from(!redraw);
                    queue.progress.camera_redraws += u64::from(camera_redraw);
                    queue.progress.motion_redraws += u64::from(motion_redraw);
                    queue.progress.preparation.add(stats.preparation);
                    queue.progress.joints.add(stats.joint_work);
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
                    queue.follow = None;
                    let stale = queue.pending.take();
                    queue.progress.latest = Some(result);
                    drop(queue);
                    drop(stale);
                    break;
                }
                queue.progress.latest = Some(result);
                if let Some(follow) = &mut queue.follow
                    && follow.serial == id
                {
                    if interpolating || (view.camera_refresh && update.is_some()) {
                        follow.animating = interpolating;
                        follow.next = start + follow.interval;
                        if !interpolating {
                            snapshot.view.motion = None;
                        }
                        retained = Some(snapshot);
                    } else {
                        queue.follow = None;
                    }
                }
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

    /// Limit render starts, including retained camera and motion updates.
    /// Zero removes the cap. A new setting takes effect immediately.
    pub fn set_frame_limit(&self, fps: u32) -> Result<()> {
        if fps != 0 && !(10..=10_000).contains(&fps) {
            return Err(invalid("invalid render rate"));
        }
        let mut q = self.inbox.queue.lock().unwrap();
        if q.stop {
            return Err(invalid("render worker stopped"));
        }
        if q.progress.frame_limit != fps {
            q.progress.frame_limit = fps;
            q.period =
                (fps != 0).then(|| Duration::from_nanos(1_000_000_000u64.div_ceil(u64::from(fps))));
            q.earliest = None;
            drop(q);
            self.inbox.notify();
        }
        Ok(())
    }

    // A native presentation or Reset must not race a retained camera update.
    pub(super) fn pause_camera(&self) {
        let mut q = self.inbox.queue.lock().unwrap();
        q.draining = matches!(q.pending, Some(Job::Draw(..)));
        q.earliest = None;
        if q.follow.take().is_some() || q.draining {
            drop(q);
            self.inbox.notify();
        }
    }

    pub(super) fn idle(&self) -> bool {
        let q = self.inbox.queue.lock().unwrap();
        !q.redrawing && q.progress.submitted == q.progress.completed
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
            || q.redrawing
            || q.follow.is_some()
            || q.progress.submitted != q.progress.completed
            || self.is_finished()
        {
            return Err(invalid("reset requires an idle render worker"));
        }
        q.pending = Some(Job::Reset(size, samples, vsync, send));
        q.earliest = None;
        drop(q);
        self.inbox.notify();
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
        self.submit_scene(frame, projection, sample, None, Vec::new(), Vec::new())
    }

    pub(super) fn submit_scene(
        &self,
        frame: Frame,
        projection: Option<Matrix>,
        sample: Option<super::camera::Sample>,
        motion: Option<super::motion::Motion>,
        textures: Vec<TexturePass>,
        copies: Vec<super::blit::Transfer>,
    ) -> Result<u64> {
        if self.is_finished() {
            return Err(invalid("render worker exited"));
        }
        self.inbox.submit(
            frame,
            View {
                projection,
                sample,
                motion,
                textures,
                copies,
                ..Default::default()
            },
        )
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
    let inbox = Arc::new(Mailbox::default());
    for _ in 0..100 {
        inbox.submit(Frame::default(), View::default()).unwrap();
    }
    inbox.close();
    assert!(inbox.submit(Frame::default(), View::default()).is_err());
    assert!(matches!(inbox.receive(None), Some(Job::Draw(100, ..))));
    assert!(inbox.receive(None).is_none());
    assert_eq!(inbox.queue.lock().unwrap().progress.replaced, 99);
}

#[test]
fn new_submission_and_shutdown_preempt_camera_updates() {
    use super::{IDENTITY, camera::Mouse};
    let inbox = Arc::new(Mailbox::default());
    let mouse = Mouse::with_refresh(500, 60).unwrap();
    let view = || View {
        projection: Some(IDENTITY),
        sample: mouse.sample(),
        ..Default::default()
    };
    inbox.submit(Frame::default(), view()).unwrap();
    assert!(matches!(inbox.receive(None), Some(Job::Draw(1, ..))));
    mouse.relative(20, 0);
    mouse.relative(10, 0);
    assert!(
        inbox
            .queue
            .lock()
            .unwrap()
            .follow
            .as_ref()
            .unwrap()
            .requested
    );
    inbox.submit(Frame::default(), view()).unwrap();
    assert!(matches!(inbox.receive(None), Some(Job::Draw(2, ..))));
    assert!(
        !inbox
            .queue
            .lock()
            .unwrap()
            .follow
            .as_ref()
            .unwrap()
            .requested
    );
    mouse.relative(-1, 0);
    assert!(matches!(
        inbox.receive(Some(Instant::now())),
        Some(Job::Discard)
    ));
    assert!(inbox.queue.lock().unwrap().follow.is_none());
    inbox.submit(Frame::default(), view()).unwrap();
    assert!(matches!(inbox.receive(None), Some(Job::Draw(3, ..))));
    mouse.relative(-2, 0);
    inbox.close();
    assert!(inbox.receive(None).is_none());
    let q = inbox.queue.lock().unwrap();
    assert_eq!((q.progress.submitted, q.progress.replaced), (3, 0));
    assert!(q.follow.is_none());
}

#[test]
fn frame_deadlines_cover_redraws_and_allow_replacing_the_latest_frame() {
    use super::{IDENTITY, camera::Mouse};
    let inbox = Arc::new(Mailbox::default());
    let mouse = Mouse::with_refresh(500, 120).unwrap();
    let view = View {
        projection: Some(IDENTITY),
        sample: mouse.sample(),
        ..Default::default()
    };
    inbox.submit(Frame::default(), view).unwrap();
    assert!(matches!(inbox.receive(None), Some(Job::Draw(1, ..))));
    mouse.relative(20, 0);
    let next = Instant::now() + Duration::from_millis(32);
    inbox.queue.lock().unwrap().earliest = Some(next);
    assert!(matches!(inbox.receive(Some(next)), Some(Job::Discard)));
    inbox.submit(Frame::default(), View::default()).unwrap();
    inbox.submit(Frame::default(), View::default()).unwrap();
    assert!(matches!(inbox.receive(None), Some(Job::Draw(3, ..))));
    assert!(Instant::now() >= next);
    let q = inbox.queue.lock().unwrap();
    assert_eq!(q.progress.replaced, 1);
}

#[test]
fn frame_limit_is_interruptible_and_presents_the_last_colour() {
    use super::Driver;
    let gpu = Renderer::new(Driver::Warp, 16, 8).unwrap();
    let worker = RenderWorker::spawn(gpu, Executor::new(0).unwrap().into()).unwrap();
    let settings = |fps| worker.set_frame_limit(fps);
    assert!(settings(9).is_err());
    assert!(settings(10001).is_err());
    settings(60).unwrap();
    let wait = |id| {
        let until = Instant::now() + Duration::from_secs(3);
        while worker.progress().completed != id {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let start = Instant::now();
    for _ in 0..5 {
        wait(worker.submit(Frame::default()).unwrap());
    }
    assert!(start.elapsed() >= Duration::from_nanos(4 * 16_666_667));
    assert_eq!(worker.progress().frame_limit, 60);
    assert_eq!(worker.progress().passes, 5);
    // Keep an artificial deadline far away to distinguish a real wakeup
    // from a regular frame that happened to be ready when we checked.
    let defer = || {
        worker.inbox.queue.lock().unwrap().earliest = Some(Instant::now() + Duration::from_secs(6));
        let id = worker.submit(Frame::default()).unwrap();
        std::thread::sleep(Duration::from_millis(3));
        assert!(worker.progress().completed < id);
        id
    };
    let id = defer();
    worker.pause_camera();
    wait(id);
    let id = defer();
    settings(0).unwrap();
    wait(id);
    assert_eq!(worker.progress().frame_limit, 0);
    let id = defer();
    assert_eq!(
        worker
            .submit(Frame {
                clear: [0., 1., 0., 1.],
                ..Default::default()
            })
            .unwrap(),
        id + 1
    );
    worker.close();
    assert!(worker.set_frame_limit(30).is_err());
    wait(id + 1);
    let (mut gpu, p) = worker.join().unwrap();
    assert_eq!((p.passes, p.rendered, p.replaced), (8, 8, 1));
    assert!(gpu.pixels().unwrap().iter().all(|p| *p == [0, 255, 0, 255]));
}

#[test]
fn sampled_target_restores_main_attachments_even_on_failure() {
    use super::{Blend, Draw, Driver, Occlusion, Target, Vertex};
    let mut gpu = Renderer::with_samples(Driver::Warp, 16, 8, 2).unwrap();
    gpu.set_occlusion(Occlusion::On);
    let pool = Executor::new(0).unwrap();
    let assets = gpu.assets();
    let verts = [
        [-1., 1., 0.4],
        [1., 1., 0.4],
        [1., -1., 0.4],
        [-1., -1., 0.4],
    ]
    .map(|position| Vertex {
        position,
        ..Default::default()
    });
    let mesh = assets.mesh(&verts, &[0, 1, 2, 0, 2, 3]).unwrap();
    for opaque in [false, true] {
        let target = Target::sampled(&assets.device, [4, 4], opaque).unwrap();
        let texture = assets.sampled_target(&target).unwrap();
        let mut pass = TexturePass {
            target: target.clone(),
            frame: Frame::default(),
        };
        pass.frame.clear[0] = f32::NAN;
        assert!(pass.render(&mut gpu, &pool).is_err());
        assert_eq!(
            (gpu.size(), gpu.samples(), gpu.occlusion.mode),
            ([16, 8], 2, Occlusion::On)
        );
        let pass = TexturePass {
            target,
            frame: Frame {
                clear: [0., 1., 0., 0.25],
                ..Default::default()
            },
        };
        pass.render(&mut gpu, &pool).unwrap();
        let mut draw = Draw::new(mesh.clone());
        draw.texture = Some(texture);
        draw.blend = Blend::Copy;
        let main = Frame {
            draws: vec![draw],
            ..Default::default()
        };
        gpu.draw(&main, &pool).unwrap();
        let pixels = gpu.pixels().unwrap();
        let expected = [0, 255, 0, if opaque { 255 } else { 64 }];
        assert_eq!(pixels.len(), 128);
        assert!(
            pixels.iter().all(|p| *p == expected),
            "{:?} {expected:?}",
            pixels[66]
        );
    }
}
