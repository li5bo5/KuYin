<template>
  <div class="view-container">
    <div class="view-header">
      <div class="header-left">
        <h1 class="view-title">播放历史</h1>
        <p class="view-subtitle">本地最近播放记录（上限自动保留最新 200 首）</p>
      </div>
      <div class="header-actions">
        <button class="fluent-btn" @click="loadHistory">
          <SvgIcon name="refresh" :size="14" />
          刷新列表
        </button>
        <button
          :class="['fluent-btn', { 'danger-confirm': confirmClear }]"
          :disabled="historySongs.length === 0"
          @click="handleClearHistoryClick"
        >
          <SvgIcon name="trash" :size="14" />
          {{ confirmClear ? '确认清空？' : '清空历史' }}
        </button>
        <button
          class="fluent-btn fluent-btn-primary"
          @click="playAllHistory"
          :disabled="historySongs.length === 0"
        >
          <SvgIcon name="play" :size="14" />
          播放全部
        </button>
        <button
          class="fluent-btn"
          @click="appendAllHistory"
          :disabled="historySongs.length === 0"
        >
          <SvgIcon name="playlist-add" :size="14" />
          添加队列
        </button>
      </div>
    </div>

    <div v-if="loading" class="loading-state">
      <p>正在读取本地播放历史...</p>
    </div>

    <div v-else-if="historySongs.length === 0" class="empty-state">
      <p>暂无播放历史，去「发现」或「榜单」听听好歌吧</p>
    </div>

    <div v-else class="list-wrapper">
      <VirtualSongList :songs="historySongs" />
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, onMounted, onUnmounted } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import VirtualSongList from '../components/VirtualSongList.vue';
import SvgIcon from '../components/SvgIcon.vue';
import { usePlayerStore, type Track } from '../stores/player';

const playerStore = usePlayerStore();
const historySongs = ref<Track[]>([]);
const loading = ref(true);
const confirmClear = ref(false);
let clearTimer: number | null = null;

function resetClearConfirm() {
  confirmClear.value = false;
  if (clearTimer !== null) {
    clearTimeout(clearTimer);
    clearTimer = null;
  }
}

async function loadHistory() {
  loading.value = true;
  try {
    historySongs.value = await invoke<Track[]>('get_history', { limit: 200 });
  } catch (err) {
    console.warn('获取播放历史失败:', err);
  } finally {
    loading.value = false;
  }
}

async function handleClearHistoryClick() {
  if (!confirmClear.value) {
    confirmClear.value = true;
    clearTimer = window.setTimeout(() => {
      confirmClear.value = false;
      clearTimer = null;
    }, 3000);
    return;
  }
  resetClearConfirm();
  try {
    await invoke('clear_history');
    historySongs.value = [];
    playerStore.showToast('本地播放历史已清空');
  } catch (err: any) {
    playerStore.showToast(`清空失败：${String(err)}`);
  }
}

function playAllHistory() {
  if (historySongs.value.length > 0) {
    playerStore.setQueue(historySongs.value, 0);
  }
}

function appendAllHistory() {
  if (historySongs.value.length > 0) {
    playerStore.appendQueue(historySongs.value);
  }
}

onMounted(() => {
  loadHistory();
});

onUnmounted(() => {
  resetClearConfirm();
});
</script>

<style scoped>
.view-container {
  width: 100%;
  height: 100%;
  padding: 20px 24px;
  display: flex;
  flex-direction: column;
}

.view-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 16px;
}

.header-actions {
  display: flex;
  gap: 8px;
}

.danger-confirm {
  color: #dc2626;
  border-color: rgba(220, 38, 38, 0.45);
  background: rgba(220, 38, 38, 0.1);
}

.view-title {
  font-size: 22px;
  font-weight: 700;
}

.view-subtitle {
  font-size: 12px;
  color: var(--text-secondary);
  margin-top: 2px;
}

.loading-state,
.empty-state {
  margin-top: 80px;
  text-align: center;
  color: var(--text-tertiary);
}

.list-wrapper {
  flex: 1;
  min-height: 0;
}
</style>
