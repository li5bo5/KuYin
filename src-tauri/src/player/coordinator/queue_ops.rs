use std::sync::atomic::Ordering;

use crate::platform::smtc::SmtcManager;

use super::super::model::{PlaybackMode, Track};
use super::PlaybackCoordinator;

impl PlaybackCoordinator {
    pub async fn set_mode(&self, mode: PlaybackMode) {
        {
            let mut q = self.queue.lock().await;
            q.set_mode(mode);
        }
        self.persist_snapshot_now().await;
    }

    pub async fn set_queue(
        &self,
        tracks: Vec<Track>,
        start_index: Option<usize>,
    ) -> Result<(), String> {
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        let first_to_play = {
            let mut q = self.queue.lock().await;
            q.set_queue(tracks, start_index);
            q.get_current_track()
        };
        self.queue_dirty.store(true, Ordering::SeqCst);

        self.consecutive_failures.store(0, Ordering::SeqCst);
        if let Some(track) = first_to_play {
            self.paused_by_zero_volume.store(false, Ordering::SeqCst);
            self.clear_external_auto_pause(true);
            self.set_desired_playing(true);
            self.load_and_play_internal(track, 0, true).await?;
        }
        Ok(())
    }


    pub async fn insert_next_in_queue(&self, track: Track) {
        {
            let mut q = self.queue.lock().await;
            q.insert_next(track);
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.persist_snapshot_now().await;
    }

    pub async fn append_one_to_queue(&self, track: Track) {
        {
            let mut q = self.queue.lock().await;
            q.append_one(track);
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.persist_snapshot_now().await;
    }

    pub async fn append_tracks_to_queue(&self, tracks: Vec<Track>) -> usize {
        let added = {
            let mut q = self.queue.lock().await;
            q.append_tracks(tracks)
        };
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.persist_snapshot_now().await;
        added
    }

    pub async fn remove_from_queue(&self, index: usize) {
        let (removed, was_current, next_current) = {
            let mut q = self.queue.lock().await;
            let outcome = q.remove_at(index);
            (outcome.removed, outcome.was_current, q.get_current_track())
        };
        if removed.is_none() {
            return;
        }
        self.queue_dirty.store(true, Ordering::SeqCst);

        if was_current {
            if let Some(track) = next_current {
                let keep_playing = self.desired_playing.load(Ordering::SeqCst)
                    || self.engine.get_progress().await.is_playing;
                self.consecutive_failures.store(0, Ordering::SeqCst);
                let _ = self.load_and_play_internal(track, 0, keep_playing).await;
                return;
            } else {
                {
                    let mut fm = self.fm.lock().await;
                    fm.active = false;
                }
                self.paused_by_zero_volume.store(false, Ordering::SeqCst);
                self.clear_external_auto_pause(false);
                self.set_desired_playing(false);
                let _ = self.engine.pause().await;
                self.has_active_source.store(false, Ordering::SeqCst);
                self.pending_resume_ms.store(0, Ordering::SeqCst);
                self.last_known_pos_ms.store(0, Ordering::SeqCst);
                {
                    let mut rt = self.runtime.lock().await;
                    rt.track = None;
                    rt.active_url = None;
                    rt.backup_urls.clear();
                    rt.reauth_attempted = false;
                }
                {
                    let mut cg = self.tray_cover_bgra.lock().await;
                    *cg = None;
                }
                #[cfg(windows)]
                SmtcManager::update_playback_status(self.engine.raw_player(), false);
            }
        }
        self.persist_snapshot_now().await;
    }

    pub async fn move_in_queue(&self, from: usize, to: usize) {
        {
            let mut q = self.queue.lock().await;
            q.move_item(from, to);
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.persist_snapshot_now().await;
    }

    pub async fn clear_queue(&self) -> Result<(), String> {
        {
            let mut fm = self.fm.lock().await;
            fm.active = false;
        }
        {
            let mut q = self.queue.lock().await;
            q.clear();
        }
        self.queue_dirty.store(true, Ordering::SeqCst);
        self.paused_by_zero_volume.store(false, Ordering::SeqCst);
        self.clear_external_auto_pause(false);
        self.set_desired_playing(false);
        let _ = self.engine.pause().await;
        self.has_active_source.store(false, Ordering::SeqCst);
        self.pending_resume_ms.store(0, Ordering::SeqCst);
        self.last_known_pos_ms.store(0, Ordering::SeqCst);
        {
            let mut rt = self.runtime.lock().await;
            rt.track = None;
            rt.active_url = None;
            rt.backup_urls.clear();
            rt.reauth_attempted = false;
        }
        {
            let mut cg = self.tray_cover_bgra.lock().await;
            *cg = None;
        }
        #[cfg(windows)]
        SmtcManager::update_playback_status(self.engine.raw_player(), false);
        self.persist_snapshot_now().await;
        Ok(())
    }

    pub async fn get_queue_tracks(&self) -> Vec<Track> {
        let q = self.queue.lock().await;
        q.get_tracks().to_vec()
    }

}
