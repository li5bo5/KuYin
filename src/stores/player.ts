import { defineStore } from 'pinia';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { formatSafeCover, parseLrcText, type LyricLine } from '../utils/trackMapper';

export interface Track {
  hash: string;
  name: string;
  singer: string;
  album_id?: string;
  album_audio_id?: number;
  duration: number;
  cover_url?: string;
  fileid?: number;
}

export type PlaybackMode = 'sequence' | 'loop' | 'single' | 'shuffle';

export interface FmStyleItem {
  id: string;
  name: string;
  category: string;
}

export interface FmConfigPayload {
  fixed_styles: FmStyleItem[];
  slot4_style: FmStyleItem;
  more_styles: FmStyleItem[];
  selected_style_id: string;
  preview_track: Track | null;
}

export interface PlayerSnapshot {
  current_track: Track | null;
  is_playing: boolean;
  is_buffering: boolean;
  position_ms: number;
  duration_ms: number;
  volume: number;
  mode: PlaybackMode;
  quality: string;
  queue_count: number;
  current_index: number | null;
  fm_active: boolean;
  fm_style_id: string;
  fm_style_name: string;
}

let visibilityHandler: (() => void) | null = null;
let toastUnlisten: UnlistenFn | null = null;
let toastClearTimer: number | null = null;
let fetchingSnapshot = false;

export const usePlayerStore = defineStore('player', {
  state: () => ({
    snapshot: {
      current_track: null,
      is_playing: false,
      is_buffering: false,
      position_ms: 0,
      duration_ms: 0,
      volume: 1.0,
      mode: 'sequence' as PlaybackMode,
      quality: '320',
      queue_count: 0,
      current_index: null,
      fm_active: false,
      fm_style_id: 'normal',
      fm_style_name: '红心Radio',
    } as PlayerSnapshot,
    snapshotUpdatedAt: 0,
    queueTracks: [] as Track[],
    lyricLines: [] as LyricLine[],
    lyricLoading: false,
    loadedLyricHash: '',
    showLyrics: false,
    showQueue: false,
    toastMessage: '',
    pollTimer: null as number | null,
  }),

  getters: {
    currentTrack: (state) => state.snapshot.current_track,
    isPlaying: (state) => state.snapshot.is_playing,
    isBuffering: (state) => state.snapshot.is_buffering,
    positionMs: (state) => state.snapshot.position_ms,
    durationMs: (state) => state.snapshot.duration_ms,
    volume: (state) => state.snapshot.volume,
    mode: (state) => state.snapshot.mode,
    quality: (state) => state.snapshot.quality || '320',
    queueCount: (state) => state.snapshot.queue_count,
    currentIndex: (state) => state.snapshot.current_index,
    fmActive: (state) => state.snapshot.fm_active,
    fmStyleId: (state) => state.snapshot.fm_style_id || 'normal',
    fmStyleName: (state) => state.snapshot.fm_style_name || '红心Radio',
    safeCoverUrl: (state) => {
      return formatSafeCover(state.snapshot.current_track?.cover_url, 100);
    },
    currentLyricIndex: (state): number => {
      const lines = state.lyricLines;
      if (lines.length === 0) return -1;
      const pos = state.snapshot.position_ms;
      let idx = 0;
      for (let i = 0; i < lines.length; i++) {
        if (pos >= lines[i].timeMs) {
          idx = i;
        } else {
          break;
        }
      }
      return idx;
    },
  },

  actions: {
    showToast(msg: string) {
      this.toastMessage = msg;
      if (toastClearTimer) {
        clearTimeout(toastClearTimer);
      }
      toastClearTimer = window.setTimeout(() => {
        this.toastMessage = '';
      }, 3200);
    },

    async loadLyricForTrack(track: Track | null, force = false) {
      if (!track || !track.hash) {
        this.lyricLines = [];
        this.loadedLyricHash = '';
        return;
      }
      const normHash = track.hash.toLowerCase();
      if (this.lyricLoading && this.loadedLyricHash === normHash) {
        return;
      }
      if (!force && this.loadedLyricHash === normHash) {
        return;
      }
      this.loadedLyricHash = normHash;
      this.lyricLoading = true;
      try {
        const durMs = this.snapshot.duration_ms || track.duration * 1000 || 200000;
        const keyword = track.singer
          ? `${track.singer} - ${track.name}`
          : track.name;
        const lrcText = await invoke<string>('get_lyric', {
          hash: track.hash,
          durationMs: durMs,
          keyword,
          albumAudioId: track.album_audio_id ?? null,
        });
        if (this.snapshot.current_track?.hash.toLowerCase() === normHash) {
          this.lyricLines = parseLrcText(lrcText);
        }
      } catch {
        if (this.snapshot.current_track?.hash.toLowerCase() === normHash) {
          this.lyricLines = [];
        }
      } finally {
        if (this.snapshot.current_track?.hash.toLowerCase() === normHash) {
          this.lyricLoading = false;
        }
      }
    },

    async fetchSnapshot() {
      if (fetchingSnapshot || (typeof document !== 'undefined' && document.hidden)) {
        return;
      }
      fetchingSnapshot = true;
      try {
        const snap = await invoke<PlayerSnapshot>('get_snapshot');
        const prevSnap = this.snapshot;
        const prevTrack = prevSnap.current_track;
        const nextTrack = snap.current_track;
        const prevHash = prevTrack?.hash || '';
        const nextHash = nextTrack?.hash || '';

        if (
          prevTrack &&
          nextTrack &&
          prevTrack.hash === nextTrack.hash &&
          prevTrack.name === nextTrack.name &&
          prevTrack.singer === nextTrack.singer &&
          prevTrack.cover_url === nextTrack.cover_url
        ) {
          snap.current_track = prevTrack;
        }

        const timelineChanged =
          prevHash !== nextHash ||
          prevSnap.position_ms !== snap.position_ms ||
          prevSnap.duration_ms !== snap.duration_ms ||
          prevSnap.is_playing !== snap.is_playing ||
          prevSnap.is_buffering !== snap.is_buffering;

        this.snapshot = snap;
        if (timelineChanged) {
          this.snapshotUpdatedAt = performance.now();
        }

        if (nextHash && nextHash !== prevHash) {
          this.loadLyricForTrack(snap.current_track);
        } else if (!nextHash && (this.loadedLyricHash || this.lyricLines.length > 0)) {
          this.lyricLines = [];
          this.loadedLyricHash = '';
        }
      } catch (err) {
        console.warn('同步播放器快照失败:', err);
      } finally {
        fetchingSnapshot = false;
      }
    },

    async refreshQueue() {
      try {
        this.queueTracks = await invoke<Track[]>('get_queue');
      } catch (err) {
        console.warn('获取播放队列失败:', err);
      }
    },

    async startPolling() {
      if (this.pollTimer) return;
      await this.fetchSnapshot();

      this.pollTimer = window.setInterval(() => {
        this.fetchSnapshot();
      }, 500);

      if (!visibilityHandler && typeof document !== 'undefined') {
        visibilityHandler = () => {
          if (!document.hidden) {
            this.fetchSnapshot();
          }
        };
        document.addEventListener('visibilitychange', visibilityHandler);
      }

      if (!toastUnlisten) {
        toastUnlisten = await listen<string>('player-toast', (ev) => {
          if (ev.payload) {
            this.showToast(ev.payload);
          }
        });
      }
    },

    stopPolling() {
      if (this.pollTimer) {
        clearInterval(this.pollTimer);
        this.pollTimer = null;
      }
      if (visibilityHandler && typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', visibilityHandler);
        visibilityHandler = null;
      }
      if (toastUnlisten) {
        toastUnlisten();
        toastUnlisten = null;
      }
    },

    async togglePlay() {
      try {
        if (this.snapshot.is_playing) {
          await invoke('pause');
        } else {
          await invoke('play');
        }
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async next() {
      try {
        await invoke('next_track');
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async previous() {
      try {
        await invoke('previous_track');
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async seek(positionMs: number) {
      try {
        await invoke('seek', { positionMs });
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async setVolume(volume: number) {
      try {
        await invoke('set_volume', { volume: Math.max(0, Math.min(1, volume)) });
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async setMode(mode: PlaybackMode) {
      try {
        await invoke('set_mode', { mode });
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async setQuality(quality: string) {
      try {
        await invoke('set_quality', { quality });
        await this.fetchSnapshot();
        this.showToast(`首选音质已切换为 ${quality === 'flac' ? '无损 FLAC' : quality + 'K'}`);
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async playSong(track: Track) {
      try {
        await invoke('play_song', { track });
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async playQueueIndex(index: number) {
      try {
        await invoke('play_queue_index', { index });
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async setQueue(tracks: Track[], startIndex: number = 0) {
      try {
        await invoke('set_queue', { tracks, startIndex });
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async insertNext(track: Track) {
      try {
        await invoke('insert_next_queue', { track });
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
        this.showToast(`已添加到下一首播放：${track.name}`);
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async appendSong(track: Track) {
      try {
        await invoke('append_song_to_queue', { track });
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
        this.showToast(`已添加到队列：${track.name}`);
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async appendQueue(tracks: Track[]) {
      if (!tracks || tracks.length === 0) return;
      try {
        const count = await invoke<number>('append_queue', { tracks });
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
        this.showToast(count > 0 ? `已添加 ${count} 首` : '所选歌曲已在队列中');
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async removeFromQueue(index: number) {
      try {
        await invoke('remove_from_queue', { index });
        await this.refreshQueue();
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async moveQueueItem(from: number, to: number) {
      try {
        await invoke('move_queue_item', { from, to });
        await this.refreshQueue();
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async clearQueue() {
      try {
        await invoke('clear_queue');
        this.queueTracks = [];
        await this.fetchSnapshot();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    toggleLyrics() {
      this.showLyrics = !this.showLyrics;
      if (this.showLyrics && this.snapshot.current_track && this.lyricLines.length === 0) {
        this.loadLyricForTrack(this.snapshot.current_track, true);
      }
    },

    async toggleQueue() {
      this.showQueue = !this.showQueue;
      if (this.showQueue) {
        await this.refreshQueue();
      }
    },

    async startOrToggleFm() {
      try {
        await invoke('start_or_toggle_fm');
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
      } catch (err: any) {
        this.showToast(String(err));
      }
    },

    async fmDislikeNext() {
      try {
        await invoke('fm_dislike_next');
        await this.fetchSnapshot();
        if (this.showQueue) await this.refreshQueue();
        this.showToast('已标记不喜欢并为你切换下一首');
      } catch (err: any) {
        this.showToast(String(err));
      }
    },
  },
});
