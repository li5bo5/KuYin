<template>
  <div class="view-container">
    <!-- 栏目 1：私人 FM（标题格式统一为 22px 粗体 + 12px 副标题） -->
    <section class="discover-section">
      <div class="section-header fm-section-header">
        <div>
          <h1 class="view-title">私人 FM</h1>
          <p class="view-subtitle">
            {{ playerStore.fmActive ? `正在漫游 · ${playerStore.fmStyleName}（后台自动续播）` : '随心漫游 · 后台自动无限续播' }}
          </p>
        </div>

        <!-- 风格栏：固定 [红心Radio] [小众Radio] [热门] + 动态第 4 槽（首次默认专注，记住更多里最新选中的风格） + [更多 ▾] -->
        <div class="fm-style-bar" ref="moreMenuRef">
          <button
            v-for="item in quickStyleSlots"
            :key="item.id"
            :class="['style-pill', { active: selectedStyleId === item.id }]"
            :disabled="fmBusy"
            @click="handleSelectStyle(item, false)"
          >
            {{ item.name }}
          </button>

          <div class="more-wrap">
            <button
              :class="['style-pill more-btn', { open: showMoreMenu }]"
              :disabled="fmBusy"
              @click="showMoreMenu = !showMoreMenu"
              title="选择更多场景或电台风格"
            >
              <span>更多</span>
              <SvgIcon :name="showMoreMenu ? 'chevron-up' : 'chevron-down'" :size="12" />
            </button>

            <div v-if="showMoreMenu" class="more-popover" @mousedown.stop>
              <div
                v-for="group in groupedMoreStyles"
                :key="group.category"
                class="more-group"
              >
                <div class="more-group-title">{{ group.category }}</div>
                <div class="more-chip-grid">
                  <button
                    v-for="opt in group.items"
                    :key="opt.id"
                    :class="['more-chip', { active: selectedStyleId === opt.id }]"
                    @click="handleSelectStyle(opt, true)"
                  >
                    {{ opt.name }}
                  </button>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- 私人 FM 播放横幅卡片 -->
      <div class="fm-banner">
        <div class="fm-cover-wrap">
          <img
            v-if="displayFmCover && !fmCoverErr"
            :src="displayFmCover"
            alt="FM Cover"
            loading="lazy"
            decoding="async"
            class="fm-cover"
            @error="fmCoverErr = true"
          />
          <div v-else class="fm-cover-fallback">
            <SvgIcon name="radio" :size="28" />
          </div>
        </div>

        <div class="fm-info">
          <div class="fm-tag">
            <SvgIcon name="radio" :size="13" />
            <span>{{ activeStyleName }}</span>
          </div>
          <h3 class="fm-song-title">
            {{ activeFmTrack?.name || '点击右侧按钮开启你的专属电台' }}
          </h3>
          <p class="fm-song-artist">
            {{ activeFmTrack?.singer || '切换上方任意风格 · 播完自动续拉新歌' }}
          </p>
        </div>

        <div class="fm-controls">
          <button
            class="fluent-btn fluent-btn-primary fm-play-btn"
            :disabled="fmBusy"
            @click="handleToggleFm"
          >
            <SvgIcon :name="isFmPlaying ? 'pause' : 'play'" :size="15" />
            <span>{{ isFmPlaying ? '暂停漫游' : '开始漫游' }}</span>
          </button>
          <button
            class="fluent-btn fm-icon-btn"
            :disabled="fmBusy"
            @click="handleNextFm"
            title="下一首 FM"
          >
            <SvgIcon name="skip-forward" :size="15" />
          </button>
          <button
            class="fluent-btn fm-icon-btn"
            :disabled="!activeFmTrack"
            @click="likeFmSong"
            title="收藏当前 FM 歌曲"
          >
            <SvgIcon name="heart" :size="15" />
          </button>
          <button
            class="fluent-btn fm-icon-btn"
            :disabled="fmBusy"
            @click="handleDislikeFm"
            title="不喜欢并跳过"
          >
            <SvgIcon name="trash" :size="15" />
          </button>
        </div>
      </div>
    </section>

    <!-- 栏目 2：为你推荐（8 大概念版专属推荐卡片矩阵，支持一键直播或进详情浏览） -->
    <section class="discover-section">
      <div class="section-header">
        <div>
          <h2 class="view-title">为你推荐</h2>
          <p class="view-subtitle">每日更新 · 概念版专属曲库精选</p>
        </div>
      </div>

      <div class="rec-card-grid">
        <div
          v-for="item in recommendCards"
          :key="item.key"
          class="rec-card"
          :style="{ '--card-tint': item.tint }"
          @click="openRecommendCard(item)"
        >
          <div class="rec-badge">
            <span v-if="item.isDaily" class="rec-day-num">{{ todayDate }}</span>
            <SvgIcon v-else :name="item.icon" :size="19" />
          </div>

          <div class="rec-meta">
            <div class="rec-name">{{ item.title }}</div>
            <div class="rec-desc">{{ item.subtitle }}</div>
          </div>

          <button
            class="rec-quick-play"
            :disabled="quickPlayingKey === item.key"
            :title="`立即播放「${item.title}」`"
            @click.stop="quickPlayRecommendCard(item)"
          >
            <SvgIcon name="play" :size="13" />
          </button>
        </div>
      </div>
    </section>

    <!-- 栏目 3：歌单发现 -->
    <section class="discover-section plaza-section">
      <div class="section-header">
        <div>
          <h2 class="view-title">歌单发现</h2>
          <p class="view-subtitle">精选歌单广场</p>
        </div>
        <button
          class="fluent-btn refresh-btn"
          :disabled="loading"
          @click="refreshPlaylists"
          title="刷新歌单发现"
        >
          <SvgIcon name="refresh" :size="14" />
          <span>刷新列表</span>
        </button>
      </div>

      <div v-if="loading" class="loading-state">正在加载歌单发现...</div>
      <div v-else-if="allCards.length === 0" class="loading-state">
        暂无内容，请点击刷新重试
      </div>

      <div v-else class="card-grid" ref="gridRef">
        <div
          v-for="card in displayCards"
          :key="card.id"
          class="media-card"
          @click="openPlaylistCard(card)"
        >
          <div class="media-cover-wrap">
            <img
              v-if="card.cover && !brokenCardCovers[card.id]"
              :src="card.cover"
              alt="cover"
              loading="lazy"
              decoding="async"
              class="media-cover"
              @error="brokenCardCovers[card.id] = true"
            />
            <div v-else class="media-fallback">
              <SvgIcon name="vinyl" :size="28" />
            </div>
          </div>
          <div class="media-title" :title="card.name">{{ card.name }}</div>
          <div v-if="card.sub" class="media-sub" :title="card.sub">{{ card.sub }}</div>
        </div>
      </div>

      <!-- 严格每页 3 行换页，显示总页数 -->
      <div v-if="showPager" class="fluent-pagination discover-pager">
        <button
          class="fluent-btn pager-btn"
          :disabled="page <= 1 || loading"
          @click="changePage(page - 1)"
        >
          <SvgIcon name="chevron-left" :size="14" class="pg-icon" />
          <span class="pg-text">上一页</span>
        </button>
        <span class="fluent-page-info">第 {{ page }} / {{ totalPages }} 页</span>
        <button
          class="fluent-btn pager-btn"
          :disabled="page >= totalPages || loading"
          @click="changePage(page + 1)"
        >
          <span class="pg-text">下一页</span>
          <SvgIcon name="chevron-right" :size="14" class="pg-icon" />
        </button>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { ref, reactive, computed, watch, onMounted, onUnmounted } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import SvgIcon from '../components/SvgIcon.vue';
import { useAppStore, type DetailKind } from '../stores/app';
import {
  usePlayerStore,
  type FmConfigPayload,
  type FmStyleItem,
  type Track,
} from '../stores/player';
import { extractTracksFromResponse, formatSafeCover } from '../utils/trackMapper';

interface MediaCard {
  id: string;
  name: string;
  sub: string;
  cover: string;
  kind: 'playlist';
  totalCount?: number;
}

interface RecommendEntry {
  key: string;
  title: string;
  subtitle: string;
  kind: DetailKind;
  cardId?: number;
  icon: string;
  tint: string;
  isDaily?: boolean;
}

const recommendCards: RecommendEntry[] = [
  {
    key: 'daily',
    title: '每日推荐',
    subtitle: '每日清晨口味定制',
    kind: 'daily',
    icon: 'sparkles',
    tint: 'rgba(0, 103, 192, 0.14)',
    isDaily: true,
  },
  {
    key: 'card-3001',
    title: '私人专属',
    subtitle: '懂你口味的好歌',
    kind: 'youth_card',
    cardId: 3001,
    icon: 'sparkles',
    tint: 'rgba(14, 165, 233, 0.14)',
  },
  {
    key: 'card-3006',
    title: 'VIP专属推荐',
    subtitle: '高品会员精选曲库',
    kind: 'youth_card',
    cardId: 3006,
    icon: 'crown',
    tint: 'rgba(245, 158, 11, 0.16)',
  },
  {
    key: 'free-listen',
    title: '免费听',
    subtitle: '概念版 AI 畅听流',
    kind: 'free_listen',
    icon: 'headphones',
    tint: 'rgba(16, 185, 129, 0.15)',
  },
  {
    key: 'card-3103',
    title: '曲风盲盒',
    subtitle: '随机心动 · 切换曲风',
    kind: 'blindbox',
    cardId: 3103,
    icon: 'dice',
    tint: 'rgba(139, 92, 246, 0.15)',
  },
  {
    key: 'card-3014',
    title: 'TA也喜欢',
    subtitle: '同好都在单曲循环',
    kind: 'youth_card',
    cardId: 3014,
    icon: 'heart',
    tint: 'rgba(244, 63, 94, 0.14)',
  },
  {
    key: 'card-3005',
    title: '潮流尝鲜',
    subtitle: '新潮热歌抢先听',
    kind: 'youth_card',
    cardId: 3005,
    icon: 'flame',
    tint: 'rgba(249, 115, 22, 0.15)',
  },
  {
    key: 'card-3004',
    title: '小众宝藏佳作',
    subtitle: '发掘冷门高质好歌',
    kind: 'youth_card',
    cardId: 3004,
    icon: 'gem',
    tint: 'rgba(20, 184, 166, 0.15)',
  },
];

const appStore = useAppStore();
const playerStore = usePlayerStore();

const todayDate = new Date().getDate();
const gridRef = ref<HTMLElement | null>(null);
const moreMenuRef = ref<HTMLElement | null>(null);
const cols = ref(5);
const rows = 3;
const pageSize = computed(() => cols.value * rows);

const allCards = ref<MediaCard[]>([]);
const page = ref(1);
const loading = ref(true);
const brokenCardCovers = reactive<Record<string, boolean>>({});
const quickPlayingKey = ref('');

// 私人 FM 无状态视图数据（100% 播放与续播状态在 Rust 后端托管）
const fmConfig = ref<FmConfigPayload>({
  fixed_styles: [
    { id: 'normal', name: '红心Radio', category: '私人FM' },
    { id: 'small', name: '小众Radio', category: '私人FM' },
    { id: 'fm:1:2', name: '热门', category: '热门电台' },
  ],
  slot4_style: { id: 'fm:1320:2', name: '专注', category: '推荐场景' },
  more_styles: [],
  selected_style_id: 'normal',
  preview_track: null,
});
const fmBusy = ref(false);
const fmCoverErr = ref(false);
const showMoreMenu = ref(false);

let resizeObserver: ResizeObserver | null = null;
let resizeTimer: number | null = null;

const quickStyleSlots = computed<FmStyleItem[]>(() => [
  ...fmConfig.value.fixed_styles,
  fmConfig.value.slot4_style,
]);

const groupedMoreStyles = computed(() => {
  const map = new Map<string, FmStyleItem[]>();
  for (const item of fmConfig.value.more_styles) {
    const cat = item.category || '电台';
    const arr = map.get(cat) || [];
    arr.push(item);
    map.set(cat, arr);
  }
  return Array.from(map.entries()).map(([category, items]) => ({ category, items }));
});

const selectedStyleId = computed(() =>
  playerStore.fmActive ? playerStore.fmStyleId : fmConfig.value.selected_style_id
);

const activeStyleName = computed(() => {
  if (playerStore.fmActive && playerStore.fmStyleName) {
    return playerStore.fmStyleName;
  }
  const found =
    quickStyleSlots.value.find((s) => s.id === fmConfig.value.selected_style_id) ||
    fmConfig.value.more_styles.find((s) => s.id === fmConfig.value.selected_style_id);
  return found?.name || '红心Radio';
});

const activeFmTrack = computed<Track | null>(() => {
  if (playerStore.fmActive && playerStore.currentTrack) {
    return playerStore.currentTrack;
  }
  return fmConfig.value.preview_track;
});

const displayFmCover = computed(() =>
  formatSafeCover(activeFmTrack.value?.cover_url, 240)
);

const isFmPlaying = computed(
  () => playerStore.fmActive && playerStore.isPlaying
);

const totalPages = computed(() =>
  Math.max(1, Math.ceil(allCards.value.length / pageSize.value))
);

const displayCards = computed(() => {
  const start = (page.value - 1) * pageSize.value;
  return allCards.value.slice(start, start + pageSize.value);
});

const showPager = computed(() => totalPages.value > 1);

watch(displayFmCover, () => {
  fmCoverErr.value = false;
});

// 修复 ResizeObserver 绑定：监听 gridRef 挂载变化（不再因首屏 loading=true 错过绑定）
watch(gridRef, (el) => {
  if (resizeObserver) {
    resizeObserver.disconnect();
    resizeObserver = null;
  }
  if (el && typeof ResizeObserver !== 'undefined') {
    updateGridCols();
    resizeObserver = new ResizeObserver(() => {
      if (resizeTimer) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(updateGridCols, 100);
    });
    resizeObserver.observe(el);
  }
});

function updateGridCols() {
  const width = gridRef.value?.clientWidth || 700;
  const calculatedCols = Math.max(3, Math.floor((width + 14) / (140 + 14)));
  if (calculatedCols !== cols.value) {
    cols.value = calculatedCols;
    if (page.value > totalPages.value) {
      page.value = totalPages.value;
    }
  }
}

async function loadFmConfig(includePreview = true) {
  try {
    fmConfig.value = await invoke<FmConfigPayload>('get_fm_config', {
      includePreview,
    });
  } catch (err) {
    console.warn('读取 FM 配置失败:', err);
  }
}

async function handleSelectStyle(item: FmStyleItem, fromMore: boolean) {
  showMoreMenu.value = false;
  fmBusy.value = true;
  try {
    fmConfig.value = await invoke<FmConfigPayload>('select_fm_style', {
      styleId: item.id,
      styleName: item.name,
      fromMore,
      autoPlay: true,
    });
    await playerStore.fetchSnapshot();
    if (playerStore.showQueue) await playerStore.refreshQueue();
  } catch (err: any) {
    playerStore.showToast(`切换「${item.name}」失败：${String(err)}`);
  } finally {
    fmBusy.value = false;
  }
}

async function handleToggleFm() {
  fmBusy.value = true;
  try {
    await playerStore.startOrToggleFm();
    await loadFmConfig(false);
  } finally {
    fmBusy.value = false;
  }
}

async function handleNextFm() {
  fmBusy.value = true;
  try {
    if (!playerStore.fmActive) {
      await playerStore.startOrToggleFm();
    } else {
      await playerStore.next();
    }
  } finally {
    fmBusy.value = false;
  }
}

async function handleDislikeFm() {
  fmBusy.value = true;
  try {
    await playerStore.fmDislikeNext();
  } finally {
    fmBusy.value = false;
  }
}

async function likeFmSong() {
  if (!activeFmTrack.value) return;
  try {
    const msg = await appStore.favoriteTrackToDefault(activeFmTrack.value);
    playerStore.showToast(msg);
  } catch (err: any) {
    playerStore.showToast(err?.message || String(err));
  }
}

function openRecommendCard(item: RecommendEntry) {
  appStore.openPlaylistDetail({
    id: item.key,
    name: item.title,
    intro: item.subtitle,
    kind: item.kind,
    cardId: item.cardId,
    icon: item.icon,
    isUserList: false,
  });
}

async function quickPlayRecommendCard(item: RecommendEntry) {
  quickPlayingKey.value = item.key;
  try {
    let tracks: Track[] = [];
    if (item.kind === 'daily') {
      const res = await invoke<any>('get_daily_recommend', { refresh: false });
      tracks = extractTracksFromResponse(res);
    } else if (item.kind === 'free_listen') {
      const res = await invoke<any>('get_free_listen_songs', { refresh: false });
      tracks = extractTracksFromResponse(res);
    } else if (item.kind === 'blindbox') {
      const tagRes = await invoke<any>('get_youth_card_recommend', {
        cardId: 3103,
        tagid: null,
        pagesize: 30,
        refresh: false,
      });
      const tags: any[] = tagRes?.data?.tag_list || [];
      if (tags.length > 0 && tags[0]?.label_id) {
        const fullRes = await invoke<any>('get_youth_card_recommend', {
          cardId: 3103,
          tagid: String(tags[0].label_id),
          pagesize: 30,
          refresh: false,
        });
        tracks = extractTracksFromResponse(fullRes);
      } else {
        tracks = extractTracksFromResponse(tagRes);
      }
    } else if (item.cardId) {
      const res = await invoke<any>('get_youth_card_recommend', {
        cardId: item.cardId,
        tagid: null,
        pagesize: 30,
        refresh: false,
      });
      tracks = extractTracksFromResponse(res);
    }

    if (tracks.length > 0) {
      await playerStore.setQueue(tracks, 0);
      playerStore.showToast(`正在播放「${item.title}」(${tracks.length} 首)`);
    } else {
      playerStore.showToast(`「${item.title}」暂无可用曲目`);
    }
  } catch (err: any) {
    playerStore.showToast(`加载「${item.title}」失败：${String(err)}`);
  } finally {
    quickPlayingKey.value = '';
  }
}

async function loadSectionData(forceRefresh = false) {
  loading.value = true;
  try {
    const res = await invoke<any>('get_top_playlists', {
      page: 1,
      pagesize: 30,
      refresh: forceRefresh,
    });
    const rawList: any[] = res?.data?.special_list || res?.data?.list || [];
    const mapped: MediaCard[] = rawList
      .map((p: any) => {
        const cnt = Number(p.song_count ?? p.count ?? p.total ?? 0);
        return {
          id: String(p.global_collection_id || p.specialid || ''),
          name: String(p.specialname || p.name || '精选歌单'),
          sub: String(p.nickname || p.intro || ''),
          cover: formatSafeCover(p.flexible_cover || p.imgurl || p.cover, 240),
          kind: 'playlist' as const,
          totalCount: Number.isFinite(cnt) && cnt > 0 ? cnt : undefined,
        };
      })
      .filter((p) => !!p.id);

    for (const k of Object.keys(brokenCardCovers)) {
      delete brokenCardCovers[k];
    }
    allCards.value = mapped;
    if (page.value > totalPages.value) {
      page.value = 1;
    }
  } catch (err) {
    console.warn('加载歌单发现失败:', err);
    allCards.value = [];
  } finally {
    loading.value = false;
  }
}

function changePage(target: number) {
  if (target < 1 || target > totalPages.value) return;
  page.value = target;
}

function refreshPlaylists() {
  page.value = 1;
  loadSectionData(true);
}

function openPlaylistCard(card: MediaCard) {
  appStore.openPlaylistDetail({
    id: card.id,
    name: card.name,
    cover: card.cover,
    intro: card.sub,
    kind: card.kind,
    isUserList: false,
    totalCount: card.totalCount,
  });
}

function handleOutsideClick(e: MouseEvent) {
  if (
    showMoreMenu.value &&
    moreMenuRef.value &&
    !moreMenuRef.value.contains(e.target as Node)
  ) {
    showMoreMenu.value = false;
  }
}

onMounted(() => {
  loadFmConfig(true);
  loadSectionData();
  document.addEventListener('mousedown', handleOutsideClick);
});

onUnmounted(() => {
  document.removeEventListener('mousedown', handleOutsideClick);
  if (resizeObserver) {
    resizeObserver.disconnect();
    resizeObserver = null;
  }
  if (resizeTimer) {
    window.clearTimeout(resizeTimer);
  }
});
</script>

<style scoped>
.view-container {
  width: 100%;
  height: 100%;
  padding: 20px 24px 28px;
  display: flex;
  flex-direction: column;
  gap: 22px;
  overflow-y: auto;
}

.discover-section {
  display: flex;
  flex-direction: column;
  gap: 12px;
  flex-shrink: 0;
}

.section-header {
  display: flex;
  justify-content: space-between;
  align-items: flex-end;
  gap: 12px;
  flex-wrap: wrap;
}

.fm-section-header {
  align-items: center;
}

.view-title {
  font-size: 22px;
  font-weight: 700;
  line-height: 1.25;
}

.view-subtitle {
  font-size: 12px;
  color: var(--text-secondary);
  margin-top: 2px;
}

/* 私人 FM 风格选择胶囊栏 */
.fm-style-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  position: relative;
}

.style-pill {
  height: 28px;
  padding: 0 11px;
  border-radius: var(--radius-full);
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  color: var(--text-secondary);
  font-size: 12px;
  font-weight: 500;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  transition: all var(--duration-fast) var(--ease-fluent);
}

.style-pill:hover:not(:disabled) {
  background: var(--bg-card-hover);
  color: var(--text-primary);
}

.style-pill.active,
.style-pill.open {
  background: var(--accent-color);
  color: var(--accent-text);
  border-color: transparent;
  font-weight: 600;
}

.more-wrap {
  position: relative;
}

.more-popover {
  position: absolute;
  top: calc(100% + 8px);
  right: 0;
  width: 340px;
  max-height: 320px;
  overflow-y: auto;
  padding: 12px;
  background: var(--bg-popover);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  box-shadow: 0 14px 36px rgba(0, 0, 0, 0.2);
  z-index: 260;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.more-group-title {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-tertiary);
  margin-bottom: 6px;
}

.more-chip-grid {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.more-chip {
  padding: 4px 10px;
  border-radius: var(--radius-sm);
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  font-size: 12px;
  color: var(--text-secondary);
  transition: all var(--duration-fast);
}

.more-chip:hover {
  background: var(--bg-card-hover);
  color: var(--text-primary);
}

.more-chip.active {
  background: var(--accent-color);
  color: var(--accent-text);
  border-color: transparent;
  font-weight: 600;
}

.fm-banner {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 14px 18px;
  background: linear-gradient(135deg, rgba(0, 103, 192, 0.1), rgba(31, 217, 184, 0.1));
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
}

.fm-cover-wrap {
  width: 72px;
  height: 72px;
  border-radius: var(--radius-md);
  overflow: hidden;
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  flex-shrink: 0;
}

.fm-cover {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.fm-cover-fallback {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--accent-color);
}

.fm-info {
  flex: 1;
  min-width: 0;
}

.fm-tag {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-color);
  margin-bottom: 4px;
}

.fm-song-title {
  font-size: 15px;
  font-weight: 700;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.fm-song-artist {
  font-size: 12px;
  color: var(--text-secondary);
  margin-top: 2px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.fm-controls {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.fm-icon-btn {
  width: 32px;
  height: 32px;
  padding: 0;
}

/* 为你推荐 2 行 × 4 列卡片矩阵 */
.rec-card-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 12px;
}

@media (max-width: 860px) {
  .rec-card-grid {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

.rec-card {
  position: relative;
  display: flex;
  align-items: center;
  gap: 11px;
  padding: 12px 12px;
  background: linear-gradient(135deg, var(--card-tint, rgba(0, 103, 192, 0.1)), var(--bg-card) 72%);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-md);
  cursor: pointer;
  transition: transform var(--duration-fast), background-color var(--duration-fast), border-color var(--duration-fast);
  min-width: 0;
}

.rec-card:hover {
  transform: translateY(-2px);
  border-color: var(--accent-color);
}

.rec-badge {
  width: 40px;
  height: 40px;
  border-radius: var(--radius-md);
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  color: var(--accent-color);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.rec-day-num {
  font-size: 16px;
  font-weight: 800;
  font-variant-numeric: tabular-nums;
}

.rec-meta {
  flex: 1;
  min-width: 0;
}

.rec-name {
  font-size: 13px;
  font-weight: 700;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.rec-desc {
  font-size: 11px;
  color: var(--text-secondary);
  margin-top: 2px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.rec-quick-play {
  width: 28px;
  height: 28px;
  border-radius: var(--radius-full);
  background: var(--accent-color);
  color: var(--accent-text);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  opacity: 0.82;
  transition: transform var(--duration-fast), opacity var(--duration-fast);
}

.rec-card:hover .rec-quick-play {
  opacity: 1;
  transform: scale(1.06);
}

.plaza-section {
  flex: 1;
}

.loading-state {
  margin-top: 36px;
  text-align: center;
  color: var(--text-tertiary);
}

.card-grid {
  display: grid;
  grid-template-columns: repeat(v-bind(cols), minmax(0, 1fr));
  gap: 14px;
}

.media-card {
  padding: 10px;
  background: var(--bg-card);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-md);
  cursor: pointer;
  transition: transform var(--duration-fast), background-color var(--duration-fast);
}

.media-card:hover {
  background: var(--bg-card-hover);
  transform: translateY(-2px);
}

.media-cover-wrap {
  width: 100%;
  aspect-ratio: 1 / 1;
  border-radius: var(--radius-sm);
  overflow: hidden;
  background: var(--bg-app);
  margin-bottom: 8px;
}

.media-cover {
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.media-fallback {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-tertiary);
}

.media-title {
  font-size: 12.5px;
  font-weight: 600;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.media-sub {
  font-size: 11px;
  color: var(--text-tertiary);
  margin-top: 2px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.discover-pager {
  padding: 8px 0 4px;
}

.pager-btn {
  padding: 4px 12px;
  font-size: 12px;
}
</style>
