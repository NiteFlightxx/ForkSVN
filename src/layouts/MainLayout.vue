<template>
  <div class="source-shell" @keydown="handleShellKeydown">
    <nav class="shell-menubar" :aria-label="$t('forkUI.mainMenu')">
      <el-dropdown
        v-for="menu in shellMenus"
        :key="menu.label"
        trigger="click"
        @command="handleShellCommand"
      >
        <button class="menu-button" data-glass-button>{{ $t(menu.label) }}</button>
        <template #dropdown
          ><el-dropdown-menu
            ><el-dropdown-item
              v-for="item in menu.items"
              :key="item.command"
              :command="item.command"
              :title="item.hint ? t(item.hint) : undefined"
              :disabled="item.repository && (!workspaceStore.currentPath || workflow.busy)"
              >{{ $t(item.label) }}</el-dropdown-item
            ></el-dropdown-menu
          ></template
        >
      </el-dropdown>
    </nav>
    <div class="repository-tabs">
      <div class="repository-tab-list" role="tablist" :aria-label="$t('sourceUI.repositories')">
        <div
          v-for="path in openTabs"
          :key="path"
          class="repository-tab"
          :draggable="!workflow.busy"
          @dragstart="draggedTab = path"
          @dragover.prevent
          @drop.prevent="openTabs = reorderTabs(openTabs, draggedTab, path)"
          @auxclick.middle.prevent="closeRepositoryTab(path)"
          @contextmenu.prevent="openTabMenu($event, path)"
          :class="{ active: path === workspaceStore.currentPath }"
        >
          <button
            role="tab"
            :aria-selected="path === workspaceStore.currentPath"
            :title="path"
            :disabled="loadingTab || workflow.busy"
            @click="selectRepositoryTab(path)"
          >
            <el-icon><Folder /></el-icon><span>{{ workspaceNameFromPath(path) }}</span>
          </button>
          <button
            class="tab-close"
            :title="$t('common.close')"
            :aria-label="$t('common.close') + ': ' + workspaceNameFromPath(path)"
            :disabled="loadingTab || workflow.busy"
            @click="closeRepositoryTab(path)"
          >
            <el-icon><Close /></el-icon>
          </button>
        </div>
      </div>
      <el-dropdown trigger="click" @command="handleWorkspaceCommand"
        ><button
          class="add-repository"
          data-glass-button
          :title="$t('sourceUI.recentRepositories')"
          :aria-label="$t('sourceUI.recentRepositories')"
        >
          <el-icon><Plus /></el-icon></button
        ><template #dropdown
          ><el-dropdown-menu
            ><el-dropdown-item command="__open__"
              >{{ $t('workspace.openWorkspace') }}…</el-dropdown-item
            ><el-dropdown-item
              v-for="path in workspaceStore.recentWorkspaces"
              :key="path"
              :command="path"
              ><span :title="path"
                >{{ workspaceNameFromPath(path)
                }}<small class="recent-path">{{ path }}</small></span
              ><button
                class="recent-remove"
                :title="$t('workspace.removeWorkspace')"
                :aria-label="$t('workspace.removeWorkspace')"
                @click.stop="removeWorkspace(path)"
              >
                <el-icon
                  ><Close
                /></el-icon></button></el-dropdown-item></el-dropdown-menu></template
      ></el-dropdown>
    </div>
    <header class="repository-toolbar">
      <div class="toolbar-group toolbar-primary">
        <button
          class="tool-button icon-only"
          data-glass-button
          :title="$t('sourceUI.toggleSidebar')"
          :aria-label="$t('sourceUI.toggleSidebar')"
          :aria-pressed="compactNavigation ? mobileSidebarOpen : showSidebar"
          @click="toggleSidebar"
        >
          <el-icon><PanelLeft /></el-icon>
        </button>
        <button
          class="tool-button"
          data-glass-button
          :aria-busy="workspaceStore.isLoading"
          :disabled="!workspaceStore.currentPath || workspaceStore.isLoading || workflow.busy"
          :title="$t('menu.refresh')"
          :aria-label="$t('menu.refresh')"
          @click="refreshStatus"
        >
          <el-icon :class="{ 'is-loading': workspaceStore.isLoading }"><Refresh /></el-icon
          ><span>{{ $t('menu.refresh') }}</span>
        </button>
        <button
          class="tool-button tool-button-update"
          data-glass-button
          data-update-sweep-origin
          :data-result="updateButtonResult || undefined"
          :disabled="!workspaceStore.currentPath || workspaceStore.isLoading || workflow.busy"
          :title="updateButtonLabel"
          :aria-label="updateButtonLabel"
          :aria-busy="updating"
          @click="updateWorkspace()"
        >
          <el-icon :class="{ 'is-loading': updating }">
            <CircleCheck v-if="updateButtonResult === 'completed'" />
            <Warning v-else-if="updateButtonResult" />
            <RefreshRight v-else />
          </el-icon>
          <span>{{ $t('menu.update') }}</span>
        </button>
        <div class="toolbar-split">
          <button
            class="tool-button"
            data-glass-button
            :disabled="!workspaceStore.currentPath || workflow.busy || cleaning"
            :title="$t('svnTools.cleanup') + ' · ' + $t('svnTools.cleanupHint')"
            :aria-label="$t('svnTools.cleanup')"
            :aria-busy="cleaning"
            @click="handleShellCommand('cleanup')"
          >
            <el-icon :class="{ 'is-loading': cleaning }"><Loading v-if="cleaning" /><Brush v-else /></el-icon><span>{{ $t('common.cleanup') }}</span>
          </button>
          <el-dropdown trigger="click" :disabled="!workspaceStore.svnInfo?.url || workflow.busy" @command="handleShellCommand">
            <button class="tool-button icon-only options-button" data-glass-button :aria-label="$t('appFlow.cleanupOptions')" :title="$t('appFlow.cleanupOptions')" :disabled="!workspaceStore.svnInfo?.url || workflow.busy">
              <el-icon class="glass-menu-chevron"><ArrowDown /></el-icon>
            </button>
            <template #dropdown>
              <el-dropdown-menu>
                <el-dropdown-item command="cleanup-cache">{{ $t('appFlow.cleanupCache') }}</el-dropdown-item>
                <el-dropdown-item command="cleanup-paths">{{ $t('appFlow.cleanupPaths') }}</el-dropdown-item>
                <el-dropdown-item command="recovery">{{ $t('appFlow.recovery') }}</el-dropdown-item>
              </el-dropdown-menu>
            </template>
          </el-dropdown>
        </div>
      </div>
      <button
        class="repository-identity"
        data-glass-button
        :disabled="!workspaceStore.currentPath"
        :title="workflow.identity?.url"
        @click="focusBranches"
      >
        <el-icon><GitBranch /></el-icon>
        <span class="branch-label">{{ workflow.branchName || repositoryRevision }}</span>
        <el-icon><ArrowDown /></el-icon>
      </button>
      <div class="toolbar-group toolbar-right">
        <el-dropdown
          trigger="click"
          :disabled="!workspaceStore.currentPath"
          @command="openCurrentWorkspaceIn"
        >
          <button
            class="tool-button"
            data-glass-button
            :disabled="!workspaceStore.currentPath"
            :title="$t('menu.openIn')"
            :aria-label="$t('menu.openIn')"
          >
            <el-icon><component :is="selectedOpenTargetIcon" /></el-icon
            ><span>{{ $t('menu.openIn') }}</span
            ><el-icon class="chevron glass-menu-chevron"><ArrowDown /></el-icon>
          </button>
          <template #dropdown
            ><el-dropdown-menu
              ><el-dropdown-item
                v-for="target in ['explorer', 'vscode', 'terminal'] as const"
                :key="target"
                :command="target"
                ><el-icon><component :is="openTargetIcons[target]" /></el-icon
                >{{ $t('openIn.' + target) }}</el-dropdown-item
              ></el-dropdown-menu
            ></template
          >
        </el-dropdown>
        <button
          class="tool-button"
          data-glass-button
          :title="$t('menu.settings') + ' · Ctrl+,'"
          :aria-label="$t('menu.settings')"
          @click="navigateTo('settings')"
        >
          <el-icon><Setting /></el-icon><span>{{ $t('menu.settings') }}</span>
        </button>
      </div>
    </header>
    <main
      class="source-body"
      :class="{ 'sidebar-hidden': !showSidebar, 'sidebar-mobile-open': mobileSidebarOpen }"
      :style="{ '--sidebar-width': `${sidebarWidth}px` }"
    >
      <aside v-show="showSidebar" class="source-sidebar">
        <div class="sidebar-repository">
          <strong :title="workspaceStore.currentPath || ''">{{
            workspaceStore.currentPath
              ? workspaceNameFromPath(workspaceStore.currentPath)
              : 'ForkSVN'
          }}</strong>
        </div>
        <nav class="repository-navigation" :aria-label="$t('workspace.quickActions')">
          <button
            v-for="page in navigationPages"
            :key="page.name"
            :class="{
              active:
                routeName === page.name || (page.name === 'workspace' && routeName === 'commit'),
            }"
            :aria-current="routeName === page.name ? 'page' : undefined"
            :title="$t(page.label) + ' · ' + page.shortcut"
            :aria-label="$t(page.label)"
            @click="navigateTo(page.name)"
          >
            <el-icon><component :is="page.icon" /></el-icon><span>{{ $t(page.label) }}</span
            ><b v-if="page.count">{{ page.count > 99 ? '99+' : page.count }}</b>
          </button>
          <button
            v-if="workspaceStore.conflictedCount"
            :class="{ active: routeName === 'conflicts' }"
            :title="$t('flow.conflicts')"
            :aria-label="$t('flow.conflicts')"
            @click="navigateTo('conflicts')"
          >
            <el-icon><Warning /></el-icon><span>{{ $t('flow.conflicts') }}</span
            ><b>{{ workspaceStore.conflictedCount }}</b>
          </button>
        </nav>
        <div class="repository-navigation-scroll">
          <BranchSidebar ref="branchSidebar" />
          <details class="sidebar-stashes" open>
            <summary>
              <el-icon class="stash-chevron"><ChevronRight /></el-icon
              ><span>{{ $t('menu.stash') }}</span
              ><small>{{ stashCount }}</small
              ><button
                class="stash-manage"
                :title="$t('menu.stash')"
                :aria-label="$t('menu.stash')"
                @click.prevent="navigateTo('stash')"
              >
                <el-icon><ArrowRight /></el-icon>
              </button>
            </summary>
            <input v-if="stashCount" v-model="stashSearch" class="stash-search" type="search"
              :placeholder="$t('experience.searchStashes')" :aria-label="$t('experience.searchStashes')" />
            <button
              v-for="entry in visibleStashes"
              :key="entry.key"
              class="sidebar-stash"
              :class="{ active: routeName === 'stash' && activeStashKey === entry.key }"
              :aria-current="routeName === 'stash' && activeStashKey === entry.key ? 'true' : undefined"
              :title="`${entry.name} · ${entry.branch}`"
              @click="openStash(entry.id, entry.kind)"
              @contextmenu.prevent="openStash(entry.id, entry.kind, $event)"
            >
              <el-icon><Archive /></el-icon><span>{{ entry.name }}</span><small>{{ entry.count }}</small>
            </button>
          </details>
        </div>
        <nav class="repository-navigation sidebar-utilities" :aria-label="$t('common.action')">
          <button
            :class="{ active: routeName === 'checkout' }"
            :title="$t('menu.checkout')"
            :aria-label="$t('menu.checkout')"
            @click="navigateTo('checkout')"
          >
            <el-icon><Download /></el-icon><span>{{ $t('menu.checkout') }}</span>
          </button>
        </nav>
      </aside>
      <button
        v-if="compactNavigation && mobileSidebarOpen"
        class="sidebar-backdrop"
        :aria-label="$t('sourceUI.toggleSidebar')"
        @click="mobileSidebarOpen = false"
      ></button>
      <div
        v-show="showSidebar"
        class="sidebar-resizer"
        role="separator"
        aria-orientation="vertical"
        :aria-label="$t('flow.branches')"
        :aria-valuenow="sidebarWidth"
        :aria-valuemin="200"
        :aria-valuemax="420"
        tabindex="0"
        @pointerdown="startResize"
        @pointermove="resizeSidebar"
        @pointerup="finishResize"
        @lostpointercapture="finishResize"
        @keydown.left.prevent="setSidebarWidth(sidebarWidth - 16)"
        @keydown.right.prevent="setSidebarWidth(sidebarWidth + 16)"
      ></div>
      <section class="route-workbench">
        <div
          v-if="workspaceStore.conflictedCount && routeName !== 'conflicts'"
          class="repository-conflict-bar"
        >
          <strong>{{ $t('flow.conflicts') }} · {{ workspaceStore.conflictedCount }}</strong
          ><button @click="navigateTo('conflicts')">{{ $t('flow.conflicts') }}…</button>
        </div>
        <div class="route-content">
          <router-view v-slot="{ Component }"
            ><keep-alive :include="cachedViews"><component :is="Component" /></keep-alive
          ></router-view>
        </div>
      </section>
    </main>
    <FileContextMenu
      v-if="tabMenu.visible"
      :x="tabMenu.x"
      :y="tabMenu.y"
      :items="[
        {
          id: 'others',
          label: $t('experience.closeOthers'),
          disabled: workflow.busy,
        },
        {
          id: 'right',
          label: $t('experience.closeRight'),
          disabled: workflow.busy,
        },
      ]"
      @action="closeTabGroup"
      @close="tabMenu.visible = false"
    />
    <OperationDialog />
    <UpdateProgressDialog :can-resume="canResumeUpdate" @review="reviewUpdateConflicts" @retry="retryUpdate" />
    <el-dialog v-if="cleanupRequest" :model-value="true" :title="$t('appFlow.' + cleanupRequest.kind)"
      width="min(550px, 94vw)" @close="closeCleanupRequest">
      <p>{{ cleanupRequest.branch }}</p>
      <p>{{ $t('appFlow.' + cleanupRequest.kind + 'Hint') }}</p>
      <el-input v-if="cleanupRequest.kind === 'cleanupPaths' && !cleanupPreview" v-model="cleanupInput"
        :aria-label="$t('appFlow.cleanupPaths')" type="textarea" placeholder="Plugins/Example" />
      <template v-if="cleanupPreview">
        <p>{{ $t('appFlow.cleanupAffected', { count: cleanupPreview.nodes.length }) }}</p>
        <ul class="cleanup-scope"><li v-for="node in cleanupPreview.nodes" :key="node.path">{{ node.path }}</li></ul>
      </template>
      <p v-if="cleanupError" role="alert">{{ cleanupError }}</p>
      <template #footer>
        <el-button @click="closeCleanupRequest">{{ $t('common.cancel') }}</el-button>
        <el-button :type="cleanupPreview ? 'danger' : 'primary'" :loading="cleanupChecking"
          :disabled="workflow.busy" @click="submitCleanupRequest">{{
            $t(cleanupPreview ? 'common.delete' : cleanupRequest.kind === 'cleanupPaths' ? 'appFlow.previewCleanup' : 'common.confirm')
          }}</el-button>
      </template>
    </el-dialog>
    <el-dialog
      v-model="preferencesVisible"
      :title="$t('menu.settings')"
      width="720px"
      class="preferences-dialog"
      align-center
      :close-on-click-modal="false"
    >
      <SettingsView v-if="preferencesVisible" />
      <template #footer
        ><el-button @click="preferencesVisible = false">{{
          $t('common.close')
        }}</el-button></template
      >
    </el-dialog>
    <div class="shell-bottom">
      <ActivityPanel :can-resume-update="canResumeUpdate" :can-review-merge="canReviewMerge"
        @review-update="reviewUpdateConflicts" @retry-update="retryUpdate" @review-merge="reviewMerge" />
      <footer class="fork-status">
        <span class="status-path" :title="workspaceStore.currentPath || ''">{{
          workspaceStore.currentPath || $t('workspace.noWorkspace')
        }}</span>
        <div>
          <span v-if="workspaceStore.hasChanges">{{
            $t('workspace.changeCount', {
              count: workspaceStore.statusList.length,
            })
          }}</span
          ><span v-if="workspaceStore.svnInfo">r{{ workspaceStore.svnInfo.revision }}</span
          ><span>v{{ appVersion }}</span>
        </div>
      </footer>
    </div>
  </div>
</template>

<script setup lang="ts">
import {
  defineAsyncComponent,
  nextTick,
  reactive,
  computed,
  onMounted,
  onUnmounted,
  ref,
  watch,
} from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus/es/components/message/index'
import {
  cancelWorkspaceDiscard, executeWorkspaceDiscard, launchWorkspacePath, openWorkspaceTarget,
  previewLocalCleanup, svnCleanup, svnCleanupCache, type DiscardPreview, type OpenWorkspaceTarget,
} from '@/api/svn'
import { useWorkspaceStore } from '@/stores/workspace'
import { useStashStore } from '@/stores/stash'
import { stashRecords, selectedStashKey } from '@/utils/stashSelection'
import { useWorkspace } from '@/composables/useWorkspace'
import { useWorkspaceErrorToast } from '@/composables/useWorkspaceErrorToast'
import { appVersion } from '@/utils/appRelease'
import { useSvnUpdate, svnUpdateFeedback } from '@/composables/useSvnUpdate'
import { useAutomaticBinaryResolution } from '@/composables/useAutomaticBinaryResolution'
import { persistRepositoryUi, repositoryUi, reorderTabs, tabsToClose } from '@/utils/repositoryUi'
import FileContextMenu from '@/components/FileContextMenu.vue'
import BranchSidebar from '@/components/BranchSidebar.vue'
import OperationDialog from '@/components/OperationDialog.vue'
import UpdateProgressDialog from '@/components/UpdateProgressDialog.vue'
import ActivityPanel from '@/components/ActivityPanel.vue'
import { useWorkflowStore } from '@/stores/workflows'
import {
  GitBranch,
  Code,
  FolderOpened as FolderOpenedIcon,
  Terminal,
} from '@/components/icons/materialIcons'

const SettingsView = defineAsyncComponent(() => import('@/views/SettingsView.vue'))
const router = useRouter()
const route = useRoute()
const { t } = useI18n()
const workspaceStore = useWorkspaceStore()
const stashStore = useStashStore()
const workflow = useWorkflowStore()
onUnmounted(useAutomaticBinaryResolution())
const { updateWorkspace, updating } = useSvnUpdate()
const cleaning = ref(false)
const updateButtonResult = ref<'completed' | 'conflicts' | 'failed' | null>(null)
const updateButtonLabel = computed(() => {
  if (updating.value) return t('updateProgress.running')
  if (!updateButtonResult.value) return t('menu.update')
  return t('updateProgress.' + updateButtonResult.value, { count: svnUpdateFeedback.conflicts.length })
})
watch(
  [() => svnUpdateFeedback.finishedAt, () => workspaceStore.currentPath, () => workspaceStore.svnInfo?.url],
  ([finishedAt, workspace, branch], [previousFinishedAt], onCleanup) => {
    updateButtonResult.value = null
    if (!finishedAt || finishedAt === previousFinishedAt || workspace !== svnUpdateFeedback.workspace ||
      branch !== svnUpdateFeedback.branch) return
    const state = svnUpdateFeedback.state
    if (state === 'idle' || state === 'running') return
    updateButtonResult.value = state
    const timer = window.setTimeout(() => { updateButtonResult.value = null }, 1800)
    onCleanup(() => window.clearTimeout(timer))
  },
)
const cleanupRequest = ref<{ kind: 'cleanupCache' | 'cleanupPaths'; workspace: string; branch: string } | null>(null)
const cleanupInput = ref('')
const cleanupError = ref('')
const cleanupPreview = ref<DiscardPreview | null>(null)
const cleanupChecking = ref(false)
function closeCleanupRequest() {
  const id = cleanupPreview.value?.id
  cleanupPreview.value = null
  cleanupRequest.value = null
  if (id) void cancelWorkspaceDiscard(id).catch(() => {})
}
const canResumeUpdate = computed(() => Boolean(svnUpdateFeedback?.branch) &&
  svnUpdateFeedback.workspace === workspaceStore.currentPath &&
  svnUpdateFeedback.branch === workspaceStore.svnInfo?.url && !workflow.busy)
const canReviewMerge = computed(() => Boolean(workflow.mergeReview) && !workflow.busy &&
  workflow.mergeReview?.workspace === workspaceStore.currentPath &&
  workflow.mergeReview?.branch === workspaceStore.svnInfo?.url)
async function reviewMerge() {
  const result = workflow.mergeReview
  if (!result || !canReviewMerge.value) return
  if (workspaceStore.statusIsStale) await refreshStatus()
  if (!canReviewMerge.value || workflow.mergeReview !== result) return
  if (workspaceStore.conflictedCount || (workspaceStore.statusIsStale && result.conflicts.length)) {
    void navigateTo('conflicts')
    return
  }
  void navigateTo('workspace')
}
function reviewUpdateConflicts() {
  if (!canResumeUpdate.value) return
  svnUpdateFeedback.visible = false
  void navigateTo('conflicts')
}
function retryUpdate() {
  if (!canResumeUpdate.value || svnUpdateFeedback.state !== 'failed') return
  void updateWorkspace(svnUpdateFeedback.revision, svnUpdateFeedback.scope)
}
async function submitCleanupRequest() {
  const request = cleanupRequest.value
  if (!request || workflow.busy || cleanupChecking.value || request.workspace !== workspaceStore.currentPath ||
      request.branch !== workspaceStore.svnInfo?.url) return
  if (request.kind === 'cleanupCache') {
    closeCleanupRequest()
    try {
      await workflow.perform(t('appFlow.cleanupCache'),
        () => svnCleanupCache(request.workspace, request.branch), true, false)
    } catch (error) {
      workspaceStore.setError(String(error))
    }
    return
  }
  const id = cleanupPreview.value?.id
  if (id) {
    cleanupPreview.value = null
    closeCleanupRequest()
    try {
      const result = await workflow.perform(t('appFlow.cleanupPaths'), async () => {
        const outcome = await executeWorkspaceDiscard(id)
        if (workspaceStore.currentPath === request.workspace && workspaceStore.svnInfo?.url === request.branch &&
            !(await useWorkspace().applyStatusPatch(outcome.status))) workflow.refreshWarning = true
        return { ...outcome, output: outcome.completedPaths.join('\n') }
      }, true, false)
      if (result.error && workspaceStore.currentPath === request.workspace) workspaceStore.setError(result.error)
    } catch (error) {
      workspaceStore.setError(String(error))
    }
    return
  }
  const paths = cleanupInput.value.split(/\r?\n/).map((line) => line.trim().replace(/\\/g, '/')).filter(Boolean)
  if (!paths.length || paths.length > 50) {
    cleanupError.value = t('appFlow.invalidCleanupPaths')
    return
  }
  cleanupChecking.value = true
  cleanupError.value = ''
  try {
    const preview = await previewLocalCleanup(request.workspace, request.branch, paths)
    if (request === cleanupRequest.value) cleanupPreview.value = preview
    else void cancelWorkspaceDiscard(preview.id).catch(() => {})
  } catch (error) {
    if (request === cleanupRequest.value) cleanupError.value = String(error)
  } finally {
    cleanupChecking.value = false
  }
}
const { loadWorkspace, openWorkspace, refreshStatus, refreshStatusIfStale, refreshStatusOnFocus, openStartupWorkspace } =
  useWorkspace()
const preferencesVisible = ref(false)
const compactNavigation = ref(false)
const mobileSidebarOpen = ref(false)
function updateNavigationSize() {
  compactNavigation.value = window.matchMedia('(max-width: 700px)').matches
  if (!compactNavigation.value) mobileSidebarOpen.value = false
}
const navigationPages = computed(() => [
  {
    name: 'workspace',
    label: 'forkUI.localChanges',
    icon: 'Layers',
    shortcut: 'Ctrl+2',
    count: workspaceStore.statusList.length,
  },
  { name: 'log', label: 'experience.currentCommits', icon: 'History', shortcut: 'Ctrl+1', count: 0 },
  { name: 'recovery', label: 'appFlow.recovery', icon: 'RefreshLeft', shortcut: '', count: 0 },
])
const branchSidebar = ref<InstanceType<typeof BranchSidebar> | null>(null)
const sidebarCollapsed = ref(localStorage.getItem('orcasvn-fork-sidebar-hidden') === 'true')
const openTabs = ref<string[]>(
  (() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem('orcasvn-open-workspaces') || '[]')
      return Array.isArray(saved)
        ? [...new Set(saved.filter((p): p is string => typeof p === 'string' && p.length > 0))]
        : []
    } catch {
      return []
    }
  })()
)
const loadingTab = ref(false),
  draggedTab = ref('')
const tabMenu = reactive({ visible: false, x: 0, y: 0, path: '' })
function openTabMenu(event: MouseEvent, path: string) {
  tabMenu.visible = true
  tabMenu.x = event.clientX
  tabMenu.y = event.clientY
  tabMenu.path = path
}
async function closeTabGroup(kind: string) {
  tabMenu.visible = false
  if (workflow.busy) return
  const closing = tabsToClose(openTabs.value, tabMenu.path, kind)
  if (closing.includes(workspaceStore.currentPath || '')) {
    await selectRepositoryTab(tabMenu.path)
    if (workspaceStore.currentPath !== tabMenu.path) return
  }
  openTabs.value = openTabs.value.filter((path) => !closing.includes(path))
}

function saveRepositoryView() {
  document.dispatchEvent(new Event('orcasvn-save-view'))
  const path = workspaceStore.currentPath
  if (path) {
    const state = repositoryUi(path)
    state.route = String(route.name || 'workspace')
    state.query = { ...route.query }
    state.browsingUrl = workflow.browsingUrl || state.browsingUrl
    state.workingUrl = workflow.identity?.url || state.workingUrl
    persistRepositoryUi()
  }
}
async function restoreRepositoryView(path: string) {
  const state = repositoryUi(path)
  if (state.browsingUrl) workflow.browsingUrl = state.browsingUrl
  await router.push({
    name: state.route,
    query: state.query as Record<string, string>,
  })
  await nextTick()
  document.dispatchEvent(new Event('orcasvn-restore-view'))
}

watch(
  [
    () => workspaceStore.currentPath,
    () => workspaceStore.svnInfo?.url,
    () => workspaceStore.isLoading,
  ],
  ([path, url, loading]) => {
    if (path && url && !loading && !openTabs.value.includes(path))
      openTabs.value = [...openTabs.value, path]
  },
  { immediate: true }
)
watch(openTabs, (paths) => {
  try {
    localStorage.setItem('orcasvn-open-workspaces', JSON.stringify(paths))
  } catch {
    /* Retain the open tabs in memory. */
  }
})
watch(sidebarCollapsed, (hidden) => {
  try {
    localStorage.setItem('orcasvn-fork-sidebar-hidden', String(hidden))
  } catch {
    /* Retain the current layout. */
  }
})
async function selectRepositoryTab(path: string) {
  if (loadingTab.value || workflow.busy || path === workspaceStore.currentPath) return
  saveRepositoryView()
  loadingTab.value = true
  try {
    if (await loadWorkspace(path)) await restoreRepositoryView(path)
  } finally {
    loadingTab.value = false
  }
}
async function closeRepositoryTab(path: string) {
  if (loadingTab.value || workflow.busy) return
  saveRepositoryView()
  const index = openTabs.value.indexOf(path)
  if (workspaceStore.currentPath === path) {
    const next = openTabs.value[index + 1] || openTabs.value[index - 1]
    if (next) {
      loadingTab.value = true
      try {
        if (!(await loadWorkspace(next))) return
      } finally {
        loadingTab.value = false
      }
    } else workspaceStore.clearWorkspace()
    if (workspaceStore.currentPath) await restoreRepositoryView(workspaceStore.currentPath)
    else await router.push({ name: 'workspace' })
  }
  openTabs.value = openTabs.value.filter((tab) => tab !== path)
}
function handleShellKeydown(event: KeyboardEvent) {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) return
  if (event.key === ',') {
    event.preventDefault()
    preferencesVisible.value = true
    return
  }
  if (preferencesVisible.value) return
  const pages = { '1': 'log', '2': 'workspace', '3': 'stash' } as Record<string, string>
  if (pages[event.key]) {
    event.preventDefault()
    void navigateTo(pages[event.key])
  }
  if (event.key === 'Tab' && openTabs.value.length > 1) {
    event.preventDefault()
    const index = openTabs.value.indexOf(workspaceStore.currentPath || '')
    void selectRepositoryTab(
      openTabs.value[
        (index + (event.shiftKey ? -1 : 1) + openTabs.value.length) % openTabs.value.length
      ]
    )
  }
}
const savedSidebarWidth = Number(localStorage.getItem('orcasvn-sidebar-width'))
const sidebarWidth = ref(
  savedSidebarWidth >= 200 && savedSidebarWidth <= 420 ? savedSidebarWidth : 240
)
let resizing = false
function setSidebarWidth(value: number) {
  sidebarWidth.value = Math.max(200, Math.min(420, value))
  localStorage.setItem('orcasvn-sidebar-width', String(sidebarWidth.value))
}
function startResize(event: PointerEvent) {
  resizing = true
  ;(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId)
  event.preventDefault()
}
function resizeSidebar(event: PointerEvent) {
  if (resizing) {
    const rail = event.currentTarget as HTMLElement
    const sidebar = rail.previousElementSibling as HTMLElement | null
    if (sidebar) setSidebarWidth(event.clientX - sidebar.getBoundingClientRect().left)
  }
}
function finishResize() {
  resizing = false
}
const cachedViews = ref(['WorkspaceView', 'LogView', 'UpdateView'])
const statusRefreshIntervalMs = 60_000
let statusRefreshTimer: number | undefined
const selectedOpenTarget = ref<OpenWorkspaceTarget>('explorer')
useWorkspaceErrorToast()

const openTargetIcons = {
  explorer: FolderOpenedIcon,
  vscode: Code,
  terminal: Terminal,
} satisfies Record<OpenWorkspaceTarget, typeof FolderOpenedIcon>
const selectedOpenTargetIcon = computed(() => openTargetIcons[selectedOpenTarget.value])
const stashSearch = ref('')
const sidebarStashes = computed(() => stashRecords(workflow.stashes, stashStore.currentEntries(workspaceStore.currentPath)))
const stashCount = computed(() => sidebarStashes.value.length)
const activeStashKey = computed(() => selectedStashKey(sidebarStashes.value, route.query?.id, route.query?.kind))
const visibleStashes = computed(() => sidebarStashes.value.filter((entry) =>
  `${entry.name} ${entry.branch}`.toLowerCase().includes(stashSearch.value.trim().toLowerCase())))
watch(() => workspaceStore.currentPath, () => { stashSearch.value = ''; workflow.stashMenu = null })

const workspaceNameFromPath = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() || path

const repositoryRevision = computed(() =>
  workspaceStore.svnInfo ? `r${workspaceStore.svnInfo.revision}` : 'ForkSVN'
)

const shellMenus = [
  {
    label: 'forkUI.file',
    items: [
      { command: 'open', label: 'workspace.openWorkspace' },
      { command: 'checkout', label: 'menu.checkout' },
      { command: 'settings', label: 'menu.settings' },
    ],
  },
  {
    label: 'forkUI.view',
    items: [
      { command: 'workspace', label: 'forkUI.localChanges' },
      { command: 'log', label: 'experience.currentCommits' },
      { command: 'sidebar', label: 'sourceUI.toggleSidebar' },
    ],
  },
  {
    label: 'forkUI.repository',
    items: [
      { command: 'refresh', label: 'menu.refresh', repository: true },
      { command: 'update', label: 'menu.update', repository: true },
      { command: 'cleanup', label: 'svnTools.cleanup', hint: 'svnTools.cleanupHint', repository: true },
      { command: 'branches', label: 'flow.branches', repository: true },
      { command: 'svn-tools', label: 'svnTools.title', repository: true },
      { command: 'recovery', label: 'appFlow.recovery', repository: true },
    ],
  },
] as {
  label: string
  items: { command: string; label: string; hint?: string; repository?: boolean }[]
}[]
async function handleShellCommand(command: string) {
  if (command === 'open') return handleWorkspaceCommand('__open__')
  if (command === 'sidebar') return toggleSidebar()
  if (command === 'branches') return focusBranches()
  if (command === 'update') return updateWorkspace()
  if (command === 'cleanup-cache' || command === 'cleanup-paths') {
    const workspace = workspaceStore.currentPath, branch = workspaceStore.svnInfo?.url
    if (!workspace || !branch || workflow.busy) return
    cleanupInput.value = ''
    cleanupError.value = ''
    cleanupRequest.value = {
      kind: command === 'cleanup-cache' ? 'cleanupCache' : 'cleanupPaths',
      workspace, branch,
    }
    return
  }
  if (command === 'cleanup') {
    const path = workspaceStore.currentPath
    if (!path || workflow.busy || cleaning.value) return
    cleaning.value = true
    try {
      await workflow.perform(t('svnTools.cleanup'), () => svnCleanup(path))
    } catch (error) {
      workspaceStore.setError(String(error))
    } finally {
      cleaning.value = false
    }
    return
  }
  if (command === 'refresh') {
    if (!workflow.busy) return refreshStatus()
    return
  }
  return navigateTo(command)
}
const routeName = computed(() => String(route.name || 'workspace'))
const showSidebar = computed(() => !sidebarCollapsed.value)
watch(routeName, () => {
  mobileSidebarOpen.value = false
  if (routeName.value !== 'stash') workflow.stashMenu = null
})
async function focusBranches() {
  sidebarCollapsed.value = false
  mobileSidebarOpen.value = true
  await nextTick()
  await branchSidebar.value?.focus()
}
function toggleSidebar() {
  if (compactNavigation.value) {
    sidebarCollapsed.value = false
    mobileSidebarOpen.value = !mobileSidebarOpen.value
    return
  }
  sidebarCollapsed.value = !sidebarCollapsed.value
}
async function openStash(id: string, kind: 'full' | 'legacy' = 'full', event?: MouseEvent) {
  const path = workspaceStore.currentPath
  workflow.stashMenu = null
  saveRepositoryView()
  await router.push({ name: 'stash', query: kind === 'legacy' ? { id, kind } : { id } })
  mobileSidebarOpen.value = false
  if (event && path && workspaceStore.currentPath === path && route.name === 'stash' && activeStashKey.value === `${kind}:${id}`)
    workflow.stashMenu = { key: `${kind}:${id}`, workspace: path, x: event.clientX, y: event.clientY }
}
const navigateTo = (name: string) => {
  if (name === 'settings') {
    preferencesVisible.value = true
    return
  }
  saveRepositoryView()
  if (name === 'log') workflow.browsingUrl = workspaceStore.svnInfo?.url || ''
  return router.push(name === 'commit' ? { name: 'workspace', query: { commit: '1' } } : { name })
}

const handleWorkspaceCommand = async (command: string) => {
  if (workflow.busy) return
  saveRepositoryView()
  if (command === '__open__') {
    await openWorkspace(t('workspace.selectWorkspaceTitle'))
  } else if (command !== workspaceStore.currentPath) {
    await loadWorkspace(command)
  }
  if (workspaceStore.currentPath) await restoreRepositoryView(workspaceStore.currentPath)
}

const removeWorkspace = (path: string) => workspaceStore.removeRecentWorkspace(path, false)

const openCurrentWorkspaceIn = async (target: OpenWorkspaceTarget) => {
  if (!workspaceStore.currentPath) return

  try {
    await openWorkspaceTarget(workspaceStore.currentPath, target)
    selectedOpenTarget.value = target
  } catch (err) {
    ElMessage.error(`${t('common.error')}：${err}`)
  }
}

const refreshStatusSilently = async () => {
  if (!workspaceStore.currentPath || workspaceStore.isLoading) return
  await refreshStatusIfStale(statusRefreshIntervalMs)
}

const handleFocus = () => {
  if (!workflow.busy) void refreshStatusOnFocus()
}
onMounted(async () => {
  updateNavigationSize()
  window.addEventListener('resize', updateNavigationSize)
  window.addEventListener('focus', handleFocus)
  window.addEventListener('beforeunload', saveRepositoryView)
  await openStartupWorkspace(await launchWorkspacePath().catch(() => null))
  if (workspaceStore.currentPath) await restoreRepositoryView(workspaceStore.currentPath)
  statusRefreshTimer = window.setInterval(refreshStatusSilently, statusRefreshIntervalMs)
})

onUnmounted(() => {
  window.removeEventListener('resize', updateNavigationSize)
  window.removeEventListener('focus', handleFocus)
  window.removeEventListener('beforeunload', saveRepositoryView)
  if (statusRefreshTimer !== undefined) {
    window.clearInterval(statusRefreshTimer)
  }
})
</script>

<style scoped>
.cleanup-scope {
  max-height: min(42vh, 320px);
  overflow: auto;
  padding-inline-start: 24px;
  overflow-wrap: anywhere;
}
.shell-menubar {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 0 8px;
  border-bottom: 1px solid var(--workbench-glass-edge);
  background: var(--workbench-glass-base);
}
.menu-button {
  border: 0;
  background: none;
  color: inherit;
  font-size: var(--app-font-size-xs);
  padding: 2px 6px;
  border-radius: var(--app-radius-xs);
}
.menu-button:hover,
.menu-button[aria-expanded='true'] {
  background: var(--md-sys-state-hover);
}
.repository-identity {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 7px;
  min-width: 120px;
  max-width: 280px;
  width: 24%;
  border: 0;
  border-radius: var(--app-radius-full);
  height: 28px;
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
  color: inherit;
  padding: 3px 12px;
}
.repository-identity .branch-label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: var(--app-font-size-sm);
}
.repository-identity > .el-icon {
  flex-shrink: 0;
}
.repository-identity > .el-icon:first-child {
  color: var(--md-sys-color-primary);
}
.repository-identity:hover:not(:disabled) {
  background: var(--workbench-glass-sheen), var(--md-sys-color-primary-container);
}
.repository-toolbar > .toolbar-group {
  flex: 1;
}
.sidebar-repository {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  height: 34px;
  flex-shrink: 0;
  padding: 0 10px;
  font-size: var(--app-font-size-sm);
  border-bottom: 1px solid var(--md-sys-color-outline-variant);
  background: var(--md-sys-color-surface-container-low);
}
.sidebar-repository strong {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sidebar-repository small {
  font-size: var(--app-font-size-2xs);
  opacity: 0.65;
}
.repository-navigation {
  display: flex;
  flex-direction: column;
  gap: 1px;
  padding: 3px 5px;
  flex-shrink: 0;
  border-bottom: 1px solid var(--md-sys-color-outline-variant);
}
.repository-navigation > button,
.sidebar-stashes button {
  display: flex;
  align-items: center;
  gap: 7px;
  min-height: 26px;
  width: 100%;
  text-align: left;
  border: 0;
  border-radius: var(--app-radius);
  background: none;
  color: inherit;
  padding: 3px 8px;
  font-size: var(--app-font-size-sm);
}
.repository-navigation > button > span,
.sidebar-stashes button > span {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.repository-navigation > button.active,
.sidebar-stashes button.active {
  color: var(--md-sys-color-on-primary-container);
  background: var(--md-sys-color-primary-container);
}
.repository-navigation > button:not(.active):hover,
.sidebar-stashes button:not(.active):hover {
  background: var(--md-sys-state-hover);
}
.repository-navigation b,
.sidebar-stashes small {
  margin-left: auto;
  font-size: var(--app-font-size-2xs);
  font-weight: 600;
  min-width: 18px;
  padding-inline: 4px;
  text-align: center;
  line-height: 16px;
  border-radius: var(--app-radius-full);
  background: var(--workbench-field);
  color: var(--md-sys-color-on-surface-variant);
}
.repository-navigation-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
}
.sidebar-utilities {
  border-top: 1px solid var(--md-sys-color-outline-variant);
  border-bottom: 0;
}
.sidebar-stashes {
  padding: 4px;
  border-top: 1px solid var(--md-sys-color-outline-variant);
}
.sidebar-stashes summary {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 0 5px;
  min-height: 26px;
  font-size: var(--app-font-size-xs);
  cursor: pointer;
  list-style: none;
}
.sidebar-stashes summary::-webkit-details-marker {
  display: none;
}
.sidebar-stashes[open] .stash-chevron {
  transform: rotate(90deg);
}
.sidebar-stashes summary > .stash-manage {
  width: 24px;
  padding: 3px;
  justify-content: center;
}
.sidebar-stashes .sidebar-stash {
  padding-left: 24px;
}
.stash-search {
  width: calc(100% - 10px);
  margin: 4px 5px;
  padding: 5px 8px;
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: 6px;
  background: transparent;
  color: inherit;
  font: inherit;
}
.sidebar-stash > small { margin-left: auto; flex-shrink: 0; }
.source-shell {
  display: grid;
  grid-template-rows: 24px 32px 40px minmax(0, 1fr) auto;
  height: 100vh;
  overflow: hidden;
  background: var(--workbench-glass-chrome);
  color: var(--md-sys-color-on-surface);
}
button {
  cursor: pointer;
}
button:disabled {
  opacity: 0.35;
  cursor: default;
}
.repository-tabs {
  display: flex;
  align-items: stretch;
  min-width: 0;
  padding-inline: 6px;
}
.repository-tab-list {
  display: flex;
  align-items: stretch;
  overflow: auto;
  min-width: 0;
  scrollbar-width: thin;
}
.repository-tab {
  display: flex;
  align-items: stretch;
  min-width: 120px;
  max-width: 220px;
  position: relative;
  isolation: isolate;
  font-size: var(--app-font-size-sm);
}
.repository-tab::before {
  position: absolute;
  z-index: -1;
  inset: 3px 2px;
  border-radius: var(--workbench-control-radius);
  content: '';
  pointer-events: none;
}
.repository-tab:hover::before {
  background: var(--md-sys-state-hover);
}
.repository-tab.active::before {
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
}
.repository-tab.active > button[role='tab'] .el-icon {
  color: var(--md-sys-color-primary);
}
.repository-tab > button[role='tab'] {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex: 1;
  background: none;
  border: 0;
  padding: 0 10px;
}
.repository-tab span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.tab-close,
.add-repository {
  border: 0;
  background: none;
  padding: 0 9px;
  font-size: 19px;
}
.tab-close:hover,
.add-repository:hover {
  background: var(--md-sys-state-hover);
}
.recent-path {
  display: block;
  max-width: 450px;
  overflow: hidden;
  text-overflow: ellipsis;
  font-size: var(--app-font-size-2xs);
  opacity: 0.65;
}
.repository-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 0 12px;
  margin: 2px 6px 3px;
  background: var(--workbench-glass-control);
  border-radius: var(--workbench-frame-radius);
  box-shadow: var(--workbench-glass-rim);
  min-width: 0;
}
.toolbar-group {
  display: flex;
  align-items: center;
  gap: 3px;
  min-width: 0;
}
.toolbar-primary {
  justify-content: flex-start;
  flex: 1;
}
.toolbar-split {
  display: flex;
  align-items: center;
  flex-shrink: 0;
  border-radius: var(--app-radius-full);
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
}
.toolbar-split > .tool-button {
  border-start-end-radius: 0;
  border-end-end-radius: 0;
}
.toolbar-split .options-button {
  border-start-start-radius: 0;
  border-end-start-radius: 0;
  border-inline-start: 1px solid var(--workbench-glass-edge);
}
.toolbar-right {
  justify-content: flex-end;
}
.tool-button {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 28px;
  padding: 4px 9px;
  border: 0;
  border-radius: var(--app-radius-full);
  background: none;
  font-size: var(--app-font-size-sm);
  white-space: nowrap;
  transition: background-color var(--app-transition-fast);
}
.tool-button:hover:not(:disabled, [data-result], [aria-expanded='true']) {
  background: var(--md-sys-state-hover);
}
.tool-button-update {
  font-weight: 600;
}
.tool-button-update:not(:disabled, [data-result]) {
  background: var(--workbench-glass-primary);
  color: var(--md-sys-color-on-primary);
}
.tool-button-update:not(:disabled, [data-result]):hover {
  background: var(--md-sys-color-primary-hover);
}
.tool-button-update:disabled:not([aria-busy='true']) {
  opacity: 1;
  color: var(--md-sys-color-on-surface-variant);
  background: var(--workbench-glass-control);
  box-shadow: inset 0 0 0 1px var(--workbench-glass-edge);
}
@media (forced-colors: active) {
  .tool-button-update:disabled:not([aria-busy='true']) {
    color: GrayText;
    outline: 1px solid GrayText;
    outline-offset: -1px;
  }
}
.tool-button .el-icon {
  font-size: 17px;
}
.tool-button .chevron {
  font-size: var(--app-font-size-2xs);
}
.options-button { padding-inline: 4px; }
.toolbar-split .options-button .el-icon { font-size: 11px; }
.toolbar-divider {
  height: 20px;
  width: 1px;
  background: var(--md-sys-color-outline-variant);
  margin: 0 5px;
}
.repository-name {
  font-size: var(--app-font-size-sm);
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.current-branch {
  max-width: 220px;
}
.current-branch span {
  overflow: hidden;
  text-overflow: ellipsis;
}
.source-body {
  position: relative;
  display: grid;
  grid-template-columns:
    min(var(--sidebar-width), calc(100vw - 484px))
    4px minmax(0, 1fr);
  min-height: 0;
  overflow: hidden;
}
.source-body.sidebar-hidden {
  grid-template-columns: minmax(0, 1fr);
}
.source-sidebar {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  margin: 3px 3px 5px 6px;
  border-radius: var(--workbench-frame-radius);
  background: var(--md-sys-color-surface-container-lowest);
  box-shadow: var(--workbench-frame-shadow);
}
.sidebar-resizer {
  touch-action: none;
  cursor: col-resize;
}
.sidebar-resizer:hover,
.sidebar-resizer:focus-visible {
  background: var(--md-sys-color-primary);
}
.sidebar-stashes,
.repository-details {
  font-size: var(--app-font-size-xs);
  padding: 7px;
  border-top: 1px solid var(--md-sys-color-outline-variant);
}
summary {
  cursor: pointer;
  font-weight: 600;
  padding: 4px;
}
.sidebar-stashes button {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  padding: 5px 8px;
  background: none;
  border: 0;
  text-align: left;
  font-size: var(--app-font-size-sm);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sidebar-stashes button:hover {
  background: var(--md-sys-state-hover);
}
.repository-details small {
  display: block;
  overflow-wrap: anywhere;
  padding: 5px;
  font-size: var(--app-font-size-2xs);
  color: var(--md-sys-color-on-surface-variant);
}
.route-workbench {
  display: flex;
  flex-direction: column;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  margin: 3px 6px 5px 3px;
  border-radius: var(--workbench-frame-radius);
  background: var(--md-sys-color-surface-container-lowest);
  box-shadow: var(--workbench-frame-shadow);
}
.route-header {
  height: 32px;
  min-height: 32px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 0 12px;
  border-bottom: 1px solid var(--md-sys-color-outline-variant);
  font-size: var(--app-font-size-sm);
}
.route-header small {
  font-size: var(--app-font-size-xs);
  opacity: 0.6;
}
.route-content {
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: auto;
}
.route-content :deep(.workspace-layout) {
  height: 100%;
}
.route-content :deep(.checkout-view),
.route-content :deep(.commit-view),
.route-content :deep(.update-view),
.route-content :deep(.settings-view),
.route-content :deep(.log-view),
.route-content :deep(.diff-view),
.route-content :deep(.blame-view) {
  width: 100%;
  max-width: none;
  margin: 0;
  padding: 0;
  min-height: 100%;
}
.route-content :deep(.el-card) {
  border: 0;
  border-radius: 0;
  box-shadow: none;
}
.route-content :deep(.el-card__header) {
  padding: 8px 12px;
}
.route-content :deep(.el-card__body) {
  padding: 12px;
}
.shell-bottom {
  min-width: 0;
}
.fork-status {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  height: 24px;
  padding: 0 9px;
  border-top: 1px solid var(--workbench-glass-edge);
  background: var(--workbench-glass-base);
  font-size: var(--app-font-size-2xs);
  color: var(--md-sys-color-on-surface-variant);
}
.fork-status > span {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.fork-status > div {
  display: flex;
  gap: 12px;
  align-items: center;
  flex-shrink: 0;
}
@media (max-width: 1000px) {
  .toolbar-primary .tool-button {
    padding: 4px 6px;
  }
  .repository-name {
    max-width: 90px;
  }
}
@media (max-width: 850px) {
  .toolbar-primary .tool-button span {
    display: none;
  }
  .repository-name {
    display: none;
  }
  .current-branch {
    max-width: 140px;
  }
}
@media (max-width: 700px) {
  .route-workbench {
    margin-inline-start: 6px;
  }
}
.sidebar-backdrop {
  display: none;
}
</style>
