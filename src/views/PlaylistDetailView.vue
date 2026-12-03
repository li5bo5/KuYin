<template>
  <div class="view-container">
    <div class="top-bar">
      <div class="left-group">
        <button class="fluent-btn fluent-btn-auto" @click="appStore.activePlaylist = null">
          <SvgIcon name="chevron-left" :size="15" />
          返回
        </button>
      </div>
    </div>

    <template v-if="appStore.activePlaylist">
      <div class="playlist-hero">
        <div class="hero-cover-box">
          <img
            v-if="safeHeroCover && !heroCoverErr"
            :src="safeHeroCover"
            alt="cover"
            loading="lazy"
            decoding="async"
            class="hero-cover"
            @error="heroCoverErr = true"
          />
          <div v-else class="hero-placeholder">
            <SvgIcon :name="appStore.activePlaylist.icon || 'vinyl'" :size="32" />
          </div>
        </div>
        <div class="hero-meta">
          <h2 class="hero-name">{{ appStore.activePlaylist.name }}</h2>
          <p class="hero-desc">
            {{ activeDynamicDesc || appStore.activePlaylist.intro || `本页 ${filteredSongs.length} 首曲目` }}
          </p>
          <div class="hero-actions">
            <button
              class="fluent-btn fluent-btn-primary"
              :disabled="filteredSongs.length === 0 || playAllLoading || addQueueLoading"
              @click="playAll"
            >
              <SvgIcon name="play" :size="14" />
              {{ playAllLoading ? '加载之中' : '播放全部' }}
            </button>

            <button
              class="fluent-btn"
              :disabled="filteredSongs.length === 0 || playAllLoading || addQueueLoading"
              @click="appendAllToQueue"
            >
              <SvgIcon name="playlist-add" :size="14" />
              {{ addQueueLoading ? '添加之中' : '添加队列' }}
            </button>

            <button
              v-if="showRecommendRefreshBtn"
              class="fluent-btn"
              :disabled="detailLoading"
              @click="refreshRecommendDetail"
            >
              <SvgIcon name="refresh" :size="14" />
              {{ appStore.activePlaylist.kind === 'blindbox' ? '换批盲盒' : '刷新列表' }}
            </button>

            <button
              v-if="canCollectExternalPlaylist"
              class="fluent-btn"
              @click="handleCollectExternal"
            >
              <SvgIcon name="heart" :size="14" />
              收藏歌单
            </button>

            <input
              v-if="!isRecommendDetail"
              v-model="filterText"
              class="fluent-input filter-input"
              placeholder="快速筛选歌名/歌手..."
            />
          </div>
        </div>
      </div>

      <!-- 每日推荐历史日期切换栏 -->
      <div
        v-if="appStore.activePlaylist.kind === 'daily' && dailyHistoryList.length > 0"
        class="blindbox-tag-bar"
      >
        <button
          :class="['blindbox-pill', { active: activeDailyHistoryKey === 'today' }]"
          :disabled="detailLoading"
          @click="selectDailyToday"
        >
          今日推荐
        </button>
        <button
          v-for="item in dailyHistoryList"
          :key="item.key"
          :class="['blindbox-pill', { active: activeDailyHistoryKey === item.key }]"
          :disabled="detailLoading"
          :title="item.title"
          @click="selectDailyHistory(item)"
        >
          {{ item.label }}
        </button>
      </div>

      <!-- 曲风盲盒专属标签栏 -->
      <div
        v-if="appStore.activePlaylist.kind === 'blindbox' && blindboxTags.length > 0"
        class="blindbox-tag-bar"
      >
        <button
          v-for="tag in blindboxTags"
          :key="tag.id"
          :class="['blindbox-pill', { active: activeBlindboxTagId === tag.id }]"
          :disabled="detailLoading"
          @click="selectBlindboxTag(tag)"
        >
          {{ tag.name }}
        </button>
      </div>

      <div v-if="detailLoading" class="loading-state">正在加载曲目列表...</div>
      <div v-else-if="filteredSongs.length === 0" class="loading-state">暂无匹配曲目</div>
      <div v-else class="list-wrapper">
        <VirtualSongList
          v-if="isLocalPagedDetail"
          :songs="filteredSongs"
          :removable-list-id="isUserCloudDetail ? appStore.activePlaylist.listid : undefined"
          @song-removed="handleSongRemoved"
        />
        <VirtualSongList
          v-else
          :songs="filteredSongs"
          :server-page="detailPage"
          :server-total="filterText.trim() ? 0 : detailTotal"
          :server-has-more="detailHasMore && !filterText.trim()"
          @page-change="handleDetailPageChange"
        />
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, watch, onMounted } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import VirtualSongList from '../components/VirtualSongList.vue';
import SvgIcon from '../components/SvgIcon.vue';
import { useAppStore } from '../stores/app';
import { usePlayerStore, type Track } from '../stores/player';
import { extractTracksFromResponse, formatSafeCover } from '../utils/trackMapper';

const PAGE_SIZE = 20;

const appStore = useAppStore();
const playerStore = usePlayerStore();

interface BlindboxTag {
  id: string;
  name: string;
  desc: string;
  previewSongs: Track[];
}

interface DailyHistoryItem {
  key: string;
  historyName: string;
  date: string;
  label: string;
  title: string;
  previewSongs: Track[];
}

const playlistSongs = ref<Track[]>([]);
const detailPage = ref(1);
const detailTotal = ref(0);
const detailHasMore = ref(false);
const filterText = ref('');
const detailLoading = ref(false);
const playAllLoading = ref(false);
const addQueueLoading = ref(false);
const heroCoverErr = ref(false);
const blindboxTags = ref<BlindboxTag[]>([]);
const activeBlindboxTagId = ref('');
const todayDailySongs = ref<Track[]>([]);
const dailyHistoryList = ref<DailyHistoryItem[]>([]);
const activeDailyHistoryKey = ref('today');
let detailSeq = 0;

const safeHeroCover = computed(() =>
  formatSafeCover(appStore.activePlaylist?.cover, 240)
);

const isUserCloudDetail = computed(
  () => !!(appStore.activePlaylist?.isUserList && appStore.activePlaylist?.listid)
);

const isRecommendDetail = computed(() => {
  const k = appStore.activePlaylist?.kind;
  return k === 'daily' || k === 'youth_card' || k === 'free_listen' || k === 'blindbox';
});

const showRecommendRefreshBtn = computed(() => {
  const k = appStore.activePlaylist?.kind;
  return k === 'youth_card' || k === 'free_listen' || k === 'blindbox';
});

const isLocalPagedDetail = computed(
  () => isUserCloudDetail.value || isRecommendDetail.value
);

const activeDynamicDesc = computed(() => {
  if (appStore.activePlaylist?.kind === 'blindbox') {
    const found = blindboxTags.value.find((t) => t.id === activeBlindboxTagId.value);
    return found?.desc || '';
  }
  if (appStore.activePlaylist?.kind === 'daily' && activeDailyHistoryKey.value !== 'today') {
    const found = dailyHistoryList.value.find((d) => d.key === activeDailyHistoryKey.value);
    return found?.title || '';
  }
  return '';
});

const canCollectExternalPlaylist = computed(() => {
  const meta = appStore.activePlaylist;
  return (
    meta &&
    !meta.isUserList &&
    (meta.kind === 'playlist' || !meta.kind) &&
    !!meta.id
  );
});

const filteredSongs = computed(() => {
  const kw = filterText.value.trim().toLowerCase();
  if (!kw) return playlistSongs.value;
  return playlistSongs.value.filter(
    (s) =>
      s.name.toLowerCase().includes(kw) || s.singer.toLowerCase().includes(kw)
  );
});

function extractTotalCount(res: any): number {
  const songsData = res?.songs?.data ?? res?.songs;
  const infoItem = Array.isArray(res?.info?.data)
    ? res.info.data[0]
    : (res?.info?.data ?? res?.info);
  const d = res?.data ?? res;
  const candidates = [
    songsData?.count,
    songsData?.total,
    songsData?.total_count,
    infoItem?.count,
    infoItem?.song_count,
    infoItem?.total,
    d?.total,
    d?.count,
    d?.total_count,
    res?.total,
    appStore.activePlaylist?.totalCount,
  ];
  for (const val of candidates) {
    const n = Number(val);
    if (Number.isFinite(n) && n > 0) return n;
  }
  return 0;
}

async function handleCollectExternal() {
  const meta = appStore.activePlaylist;
  if (!meta) return;
  if (!appStore.authProfile.is_logged_in) {
    appStore.showLoginModal = true;
    playerStore.showToast('请先登录账号后再收藏歌单');
    return;
  }
  try {
    await invoke('create_or_collect_playlist', {
      name: meta.name,
      listType: 1,
      listCreateUserid: meta.createUserId ?? null,
      listCreateListid: meta.listid ?? null,
      listCreateGid: meta.id,
    });
    playerStore.showToast(`已收藏歌单「${meta.name}」`);
    await appStore.loadUserPlaylists();
  } catch (err: any) {
    playerStore.showToast(`收藏歌单失败：${String(err)}`);
  }
}

async function loadBlindboxTagSongs(
  tag: BlindboxTag,
  forceRefresh = false,
  inheritedSeq?: number
) {
  const seq = inheritedSeq ?? ++detailSeq;
  activeBlindboxTagId.value = tag.id;
  detailLoading.value = true;
  try {
    const res = await invoke<any>('get_youth_card_recommend', {
      cardId: 3103,
      tagid: tag.id,
      pagesize: 30,
      refresh: forceRefresh,
    });
    if (seq !== detailSeq) return;
    const list = extractTracksFromResponse(res);
    playlistSongs.value = list.length > 0 ? list : tag.previewSongs;
  } catch {
    if (seq !== detailSeq) return;
    playlistSongs.value = tag.previewSongs;
  } finally {
    if (seq === detailSeq) {
      detailLoading.value = false;
    }
  }
}

function selectBlindboxTag(tag: BlindboxTag) {
  if (activeBlindboxTagId.value === tag.id) return;
  loadBlindboxTagSongs(tag, false);
}

function formatHistoryDateLabel(rawDate: string, fallbackTitle: string): string {
  const clean = rawDate.replace(/\D/g, '');
  if (clean.length === 8) {
    return `${clean.slice(4, 6)}-${clean.slice(6, 8)}`;
  }
  return fallbackTitle.slice(0, 10) || rawDate;
}

function selectDailyToday() {
  if (activeDailyHistoryKey.value === 'today') return;
  detailSeq++;
  detailLoading.value = false;
  activeDailyHistoryKey.value = 'today';
  playlistSongs.value = todayDailySongs.value;
}

async function selectDailyHistory(item: DailyHistoryItem) {
  if (activeDailyHistoryKey.value === item.key) return;
  const seq = ++detailSeq;
  activeDailyHistoryKey.value = item.key;
  detailLoading.value = true;
  try {
    const res = await invoke<any>('get_daily_history', {
      mode: 'song',
      historyName: item.historyName,
      date: item.date,
    });
    if (seq !== detailSeq) return;
    const list = extractTracksFromResponse(res);
    playlistSongs.value = list.length > 0 ? list : item.previewSongs;
  } catch {
    if (seq !== detailSeq) return;
    playlistSongs.value = item.previewSongs;
  } finally {
    if (seq === detailSeq) {
      detailLoading.value = false;
    }
  }
}

function refreshRecommendDetail() {
  loadActivePlaylistTracks(true);
}

async function loadActivePlaylistTracks(forceRefresh = false) {
  const meta = appStore.activePlaylist;
  if (!meta) return;
  const seq = ++detailSeq;
  const targetPage = detailPage.value;
  detailLoading.value = true;
  heroCoverErr.value = false;
  try {
    if (meta.kind === 'daily') {
      const [todayRes, historyRes] = await Promise.allSettled([
        invoke<any>('get_daily_recommend', { refresh: forceRefresh }),
        invoke<any>('get_daily_history', { mode: 'list', historyName: null, date: null }),
      ]);
      if (seq !== detailSeq) return;
      const todayTracks =
        todayRes.status === 'fulfilled' ? extractTracksFromResponse(todayRes.value) : [];
      todayDailySongs.value = todayTracks;
      playlistSongs.value = todayTracks;
      activeDailyHistoryKey.value = 'today';

      if (historyRes.status === 'fulfilled') {
        const rawLists: any[] = historyRes.value?.data?.lists || [];
        dailyHistoryList.value = rawLists
          .map((item: any) => {
            const historyName = String(item?.history_name || '');
            const date = String(item?.date || '');
            const title = String(item?.history_title || `${date} 推荐歌单`);
            return {
              key: `${historyName}-${date}`,
              historyName,
              date,
              label: formatHistoryDateLabel(date, title),
              title,
              previewSongs: extractTracksFromResponse({
                data: { song_list: item?.song_list || [] },
              }),
            };
          })
          .filter((item) => !!item.historyName && !!item.date);
      } else {
        dailyHistoryList.value = [];
      }

      detailTotal.value = 0;
      detailHasMore.value = false;
    } else if (meta.kind === 'free_listen') {
      const res = await invoke<any>('get_free_listen_songs', { refresh: forceRefresh });
      if (seq !== detailSeq) return;
      playlistSongs.value = extractTracksFromResponse(res);
      detailTotal.value = 0;
      detailHasMore.value = false;
    } else if (meta.kind === 'youth_card' && meta.cardId) {
      const res = await invoke<any>('get_youth_card_recommend', {
        cardId: meta.cardId,
        tagid: null,
        pagesize: 30,
        refresh: forceRefresh,
      });
      if (seq !== detailSeq) return;
      playlistSongs.value = extractTracksFromResponse(res);
      detailTotal.value = 0;
      detailHasMore.value = false;
    } else if (meta.kind === 'blindbox') {
      const res = await invoke<any>('get_youth_card_recommend', {
        cardId: 3103,
        tagid: null,
        pagesize: 30,
        refresh: forceRefresh,
      });
      if (seq !== detailSeq) return;
      const rawTags: any[] = res?.data?.tag_list || [];
      const mappedTags: BlindboxTag[] = rawTags
        .map((t: any) => ({
          id: String(t.label_id || ''),
          name: String(t.label_name || '盲盒曲风'),
          desc: String(t.label_desc || ''),
          previewSongs: extractTracksFromResponse({ data: { song_list: t.song_list || [] } }),
        }))
        .filter((t) => !!t.id);
      blindboxTags.value = mappedTags;
      detailTotal.value = 0;
      detailHasMore.value = false;
      if (mappedTags.length > 0) {
        const targetTag =
          mappedTags.find((t) => t.id === activeBlindboxTagId.value) || mappedTags[0];
        await loadBlindboxTagSongs(targetTag, forceRefresh, seq);
        return;
      } else {
        playlistSongs.value = extractTracksFromResponse(res);
      }
    } else if (meta.isUserList && meta.listid) {
      const res = await invoke<any>('get_user_playlist_tracks', {
        listid: meta.listid,
        page: 1,
        pagesize: 300,
      });
      if (seq !== detailSeq) return;
      playlistSongs.value = extractTracksFromResponse(res);
      detailTotal.value = 0;
      detailHasMore.value = false;
    } else if (meta.kind === 'artist' && meta.id) {
      const res = await invoke<any>('get_artist_songs', {
        authorId: meta.id,
        page: targetPage,
        pagesize: PAGE_SIZE,
      });
      if (seq !== detailSeq) return;
      const list = extractTracksFromResponse(res);
      const total = extractTotalCount(res);
      playlistSongs.value = list;
      detailTotal.value = total;
      detailHasMore.value = total > 0 ? targetPage * PAGE_SIZE < total : list.length >= PAGE_SIZE;
    } else if (meta.kind === 'album' && meta.id) {
      const res = await invoke<any>('get_album_songs', {
        albumId: meta.id,
        page: targetPage,
        pagesize: PAGE_SIZE,
      });
      if (seq !== detailSeq) return;
      const list = extractTracksFromResponse(res);
      const total = extractTotalCount(res);
      playlistSongs.value = list;
      detailTotal.value = total;
      detailHasMore.value = total > 0 ? targetPage * PAGE_SIZE < total : list.length >= PAGE_SIZE;
    } else if (meta.id) {
      const res = await invoke<any>('get_playlist_detail', {
        id: meta.id,
        page: targetPage,
        pagesize: PAGE_SIZE,
      });
      if (seq !== detailSeq) return;
      const list = extractTracksFromResponse(res);
      const total = extractTotalCount(res);
      playlistSongs.value = list;
      detailTotal.value = total;
      detailHasMore.value = total > 0 ? targetPage * PAGE_SIZE < total : list.length >= PAGE_SIZE;
    }
  } catch (err) {
    if (seq !== detailSeq) return;
    console.warn('加载曲目列表失败:', err);
    playlistSongs.value = [];
    detailTotal.value = 0;
    detailHasMore.value = false;
  } finally {
    if (seq === detailSeq) {
      detailLoading.value = false;
    }
  }
}

function handleDetailPageChange(targetPage: number) {
  detailPage.value = targetPage;
  loadActivePlaylistTracks();
}

function handleSongRemoved(hash: string) {
  playlistSongs.value = playlistSongs.value.filter((s) => s.hash !== hash);
  appStore.loadUserPlaylists();
}

async function resolveAllCurrentTracks(): Promise<Track[]> {
  const meta = appStore.activePlaylist;
  if (!meta || filteredSongs.value.length === 0) return [];

  if (
    filterText.value.trim() ||
    isLocalPagedDetail.value ||
    (!detailHasMore.value && detailPage.value === 1)
  ) {
    return filteredSongs.value;
  }

  const all: Track[] = [];
  const seen = new Set<string>();
  for (let p = 1; p <= 3; p++) {
    let res: any;
    if (meta.kind === 'artist' && meta.id) {
      res = await invoke<any>('get_artist_songs', {
        authorId: meta.id,
        page: p,
        pagesize: 100,
      });
    } else if (meta.kind === 'album' && meta.id) {
      res = await invoke<any>('get_album_songs', {
        albumId: meta.id,
        page: p,
        pagesize: 100,
      });
    } else if (meta.id) {
      res = await invoke<any>('get_playlist_detail', {
        id: meta.id,
        page: p,
        pagesize: 100,
      });
    }
    const list = extractTracksFromResponse(res);
    for (const t of list) {
      if (!seen.has(t.hash)) {
        seen.add(t.hash);
        all.push(t);
      }
    }
    if (list.length < 100) break;
  }

  return all.length > 0 ? all : filteredSongs.value;
}

async function playAll() {
  if (!appStore.activePlaylist || filteredSongs.value.length === 0) return;
  playAllLoading.value = true;
  try {
    const finalQueue = await resolveAllCurrentTracks();
    if (finalQueue.length > 0) {
      await playerStore.setQueue(finalQueue, 0);
      if (
        !filterText.value.trim() &&
        finalQueue.length >= 300 &&
        (detailTotal.value > 300 || isUserCloudDetail.value)
      ) {
        playerStore.showToast('已加载前 300 首曲目');
      }
    }
  } catch {
    await playerStore.setQueue(filteredSongs.value, 0);
    playerStore.showToast('网络异常，已加载当前页曲目');
  } finally {
    playAllLoading.value = false;
  }
}

async function appendAllToQueue() {
  if (!appStore.activePlaylist || filteredSongs.value.length === 0) return;
  addQueueLoading.value = true;
  try {
    const finalQueue = await resolveAllCurrentTracks();
    if (finalQueue.length > 0) {
      await playerStore.appendQueue(finalQueue);
      if (
        !filterText.value.trim() &&
        finalQueue.length >= 300 &&
        (detailTotal.value > 300 || isUserCloudDetail.value)
      ) {
        playerStore.showToast('已加载前 300 首曲目');
      }
    }
  } catch {
    await playerStore.appendQueue(filteredSongs.value);
    playerStore.showToast('网络异常，已加载当前页曲目');
  } finally {
    addQueueLoading.value = false;
  }
}

watch(
  () => appStore.activePlaylist,
  (val) => {
    if (val) {
      detailPage.value = 1;
      detailTotal.value = 0;
      filterText.value = '';
      blindboxTags.value = [];
      activeBlindboxTagId.value = '';
      todayDailySongs.value = [];
      dailyHistoryList.value = [];
      activeDailyHistoryKey.value = 'today';
      loadActivePlaylistTracks();
    }
  },
  { deep: true }
);

onMounted(() => {
  if (appStore.activePlaylist) {
    loadActivePlaylistTracks();
  }
});
</script>

<style scoped>
.view-container {
  width: 100%;
  height: 100%;
  padding: 20px 24px;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.top-bar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  flex-shrink: 0;
}

.playlist-hero {
  display: flex;
  gap: 16px;
  align-items: center;
  padding: 12px 16px;
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  flex-shrink: 0;
}

.hero-cover-box {
  width: 82px;
  height: 82px;
  border-radius: var(--radius-md);
  overflow: hidden;
  flex-shrink: 0;
  background: var(--bg-app);
  border: 1px solid var(--border-subtle);
}

.hero-cover {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.hero-placeholder {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--accent-color);
}

.blindbox-tag-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  flex-shrink: 0;
}

.blindbox-pill {
  height: 28px;
  padding: 0 12px;
  border-radius: var(--radius-full);
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  font-size: 12px;
  color: var(--text-secondary);
  transition: all var(--duration-fast);
}

.blindbox-pill:hover:not(:disabled) {
  background: var(--bg-card-hover);
  color: var(--text-primary);
}

.blindbox-pill.active {
  background: var(--accent-color);
  color: var(--accent-text);
  border-color: transparent;
  font-weight: 600;
}

.hero-meta {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.hero-name {
  font-size: 17px;
  font-weight: 700;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.hero-desc {
  font-size: 12px;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.hero-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.filter-input {
  max-width: 220px;
  height: 30px;
  font-size: 12px;
}

.list-wrapper {
  flex: 1;
  min-height: 0;
}

.loading-state {
  margin-top: 64px;
  text-align: center;
  color: var(--text-tertiary);
}
</style>
