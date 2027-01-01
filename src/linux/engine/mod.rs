use std::sync::Arc;
use std::time::{Duration, Instant};

use ::gstreamer::ClockTime;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::common::gst::bus::{BusWatcher, CoreEvent};
use crate::common::gst::guard::CaptureHealth;
use crate::common::video::ring::RingBuffer;
use crate::linux::engine::gstreamer::DaemonEngineGStreamer;
use crate::linux::engine::pipewire::DaemonEnginePipewire;

const PORTAL_ATTEMPTS: u32 = 5;

/// This module handles all the gstreamer logic, including pipeline creation and capturing of frames
pub mod gstreamer;
/// This module handles all the pipewire logic, including capturing of streams and controlling audio
/// devices
pub mod pipewire;

/// The DaemonEngine struct will be responsible for handing the main process of recording the
/// screen, in addition to storing all the required fields and pipelines
pub struct DaemonEngine {
    pipewire_pipeline: DaemonEnginePipewire,
    gstreamer_pipeline: DaemonEngineGStreamer,
    ring_buffer: Arc<Mutex<RingBuffer>>,
    watcher: Option<BusWatcher>,
    started_at: Option<Instant>,
    /// we will now only use a single capture mode. no more fallbacks. will be decided in user
    /// settings.
    // TODO: No health on DMA-related paths
    health: Arc<CaptureHealth>,
}

impl DaemonEngine {
    /// Create a new DaemonEngine with a maximum duration for the ring buffer
    pub fn new(max_duration: ClockTime) -> Result<Self, WayclipError> {
        Ok(Self {
            gstreamer_pipeline: DaemonEngineGStreamer::new()?,
            pipewire_pipeline: DaemonEnginePipewire::new()?,
            ring_buffer: Arc::new(Mutex::new(RingBuffer::new(max_duration))),
            watcher: None,
            started_at: None,
            health: Arc::new(CaptureHealth::default()),
        })
    }

    /// Method to safely stop the pipeline, managers and watcher.
    pub async fn stop(&mut self) -> Result<(), WayclipError> {
        self.stop_watcher();

        let p = self.gstreamer_pipeline.pipeline.clone();
        let gst = tokio::task::spawn_blocking(move || p.set_state(::gstreamer::State::Null))
            .await
            .map_err(|e| WayclipError::Validation(e.to_string().into()))?;
        let pw = self.pipewire_pipeline.stop().await;

        gst.map(|_| ()).map_err(WayclipError::from).and(pw)
    }

    /// Returns the clone of the ring
    pub fn ring(&self) -> Arc<Mutex<RingBuffer>> {
        Arc::clone(&self.ring_buffer)
    }

    /// Method to setup and start the engine, and start recording straight away
    pub async fn setup(
        &mut self,
        user_settings: &UserSettings,
        sender: mpsc::Sender<CoreEvent>,
    ) -> Result<(), WayclipError> {
        // TODO: Remove?
        let mut delay = Duration::from_secs(1);
        for attempt in 1..=PORTAL_ATTEMPTS {
            match self.pipewire_pipeline.setup_screncast().await {
                Ok(_) => break,
                Err(e) if attempt < PORTAL_ATTEMPTS => {
                    log::warn!(
                        "portal not ready {attempt}/{PORTAL_ATTEMPTS}: {e}. retrying in {}s",
                        delay.as_secs()
                    );
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Err(e) => return Err(e),
            }
        }

        self.gstreamer_pipeline.setup_gstreamer(
            user_settings,
            &self.pipewire_pipeline.connection_data,
            &self.pipewire_pipeline.manager,
            Arc::clone(&self.ring_buffer),
            Arc::clone(&self.health),
        )?;

        self.gstreamer_pipeline.start().await?;

        self.watch(sender)?;
        self.started_at = Some(Instant::now());

        Ok(())
    }

    /// Gives back copy of the health
    pub fn get_health(&self) -> Arc<CaptureHealth> {
        Arc::clone(&self.health)
    }

    //pub async fn restart_pipeline(
    //    &mut self,
    //    user_settings: &UserSettings,
    //    sender: mpsc::Sender<CoreEvent>,
    //) -> Result<(), WayclipError> {
    //    self.rebuild_gstreamer(user_settings, sender).await
    //}

    //async fn rebuild_gstreamer(
    //    &mut self,
    //    user_settings: &UserSettings,
    //    sender: mpsc::Sender<CoreEvent>,
    //) -> Result<(), WayclipError> {
    //    self.started_at = None;
    //    self.stop_watcher();

    //    let old = self.gstreamer_pipeline.pipeline.clone();
    //    match tokio::task::spawn_blocking(move || old.set_state(::gstreamer::State::Null)).await {
    //        Ok(Err(e)) => log::warn!("old pipeline NULL failed: {e}"),
    //        Err(e) => log::warn!("NULL task failed: {e}"),
    //        Ok(Ok(())) => {}
    //    }

    //    {
    //        let mut ring = self.ring_buffer.lock();
    //        ring.begin_resync();
    //        ring.video_last_instant = None;
    //        ring.audio_last_instant = None;
    //    }
    //    self.health.reset();

    //    self.gstreamer_pipeline = DaemonEngineGStreamer::new()?;
    //    self.gstreamer_pipeline.setup_gstreamer(
    //        user_settings,
    //        &self.pipewire_pipeline.connection_data,
    //        &self.pipewire_pipeline.manager,
    //        Arc::clone(&self.ring_buffer),
    //        Arc::clone(&self.health),
    //    )?;
    //    self.gstreamer_pipeline.start().await?;

    //    self.watch(sender)?;
    //    self.started_at = Some(Instant::now());
    //    Ok(())
    //}

    /// Checks if the pipeline has stalled. First checks if its running, then if the elapsed time
    /// since last frame exceedes the limit
    pub fn is_stalled(&self, limit: Duration) -> bool {
        let Some(started) = self.started_at else {
            return false;
        };

        match self.ring_buffer.lock().video_last_instant {
            Some(last) => last.elapsed() > limit,
            None => started.elapsed() > limit,
        }
    }

    /// Get the elapsed time since the start of capture
    pub fn uptime(&self) -> Option<Duration> {
        self.started_at.map(|s| s.elapsed())
    }

    /// Method to recover the pipeline. The old pipeline is fully torn down, pipewire is closed,
    /// and the rign buffer is drained. Afterwards, the same setup is ran
    pub async fn recover(
        &mut self,
        user_settings: &UserSettings,
        sender: mpsc::Sender<CoreEvent>,
    ) -> Result<(), WayclipError> {
        self.started_at = None;
        self.stop_watcher();

        let old = self.gstreamer_pipeline.pipeline.clone();
        match tokio::task::spawn_blocking(move || old.set_state(::gstreamer::State::Null)).await {
            Ok(Err(e)) => log::warn!("old pipeline NULL failed: {e}"),
            Err(e) => log::warn!("NULL task failed: {e}"),
            Ok(Ok(())) => {}
        }

        if let Err(e) = self.pipewire_pipeline.stop().await {
            log::warn!("closing old portal session error: {e}");
        }

        {
            let mut ring = self.ring_buffer.lock();
            ring.begin_resync();
            ring.video_last_instant = None;
            ring.audio_last_instant = None;
        }

        self.gstreamer_pipeline = DaemonEngineGStreamer::new()?;
        self.setup(user_settings, sender).await
    }

    //pub async fn retry(&mut self, sender: mpsc::Sender<CoreEvent>) -> Result<(), WayclipError> {
    //    self.started_at = None;
    //    self.stop_watcher();
    //    {
    //        let mut ring = self.ring_buffer.lock();
    //        ring.begin_resync();
    //        ring.video_last_instant = None;
    //        ring.audio_last_instant = None;
    //    }
    //    self.health.reset();

    //    let p = self.gstreamer_pipeline.pipeline.clone();
    //    if let Ok(Err(e)) | Err(e) =
    //        tokio::task::spawn_blocking(move || p.set_state(::gstreamer::State::Null))
    //            .await
    //            .map_err(|e| WayclipError::Validation(e.to_string().into()))
    //    {
    //        log::warn!("pipeline NULL before retry failed: {e}");
    //    }

    //    self.watch(sender)?;
    //    self.gstreamer_pipeline.start().await?;
    //    self.started_at = Some(Instant::now());
    //    Ok(())
    //}

    fn watch(&mut self, sender: mpsc::Sender<CoreEvent>) -> Result<(), WayclipError> {
        self.watcher = Some(self.gstreamer_pipeline.pipeline.spawn_watcher(sender)?);
        Ok(())
    }

    /// Method to stop the watcher, using the Drop impl
    pub fn stop_watcher(&mut self) {
        self.watcher = None;
    }
}
