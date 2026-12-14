<template>
  <div class="settings-view">
    <nav class="preferences-tabs" role="tablist" :aria-label="$t('menu.settings')">
      <button
        v-for="(tab, index) in preferenceTabs"
        :key="tab.name"
        data-glass-button
        :id="`${preferenceId}-preference-${tab.name}`"
        role="tab"
        :aria-selected="activeTab === tab.name"
        :aria-controls="`${preferenceId}-preference-panel-${tab.name}`"
        :tabindex="activeTab === tab.name ? 0 : -1"
        :class="{ active: activeTab === tab.name }"
        @click="activeTab = tab.name"
        @keydown="handleTabKeydown($event, index)"
      >
        {{ $t(tab.label) }}
      </button>
    </nav>
    <div class="preferences-content">
      <section
        v-for="tab in preferenceTabs"
        v-show="activeTab === tab.name"
        :key="tab.name"
        :id="`${preferenceId}-preference-panel-${tab.name}`"
        role="tabpanel"
        :aria-labelledby="`${preferenceId}-preference-${tab.name}`"
        tabindex="0"
      >
        <el-form
          v-if="tab.name === 'general'"
          :model="settings"
          label-width="172px"
          class="settings-form"
          label-position="right"
        >
          <el-form-item :label="$t('language.label')" class="form-item">
            <el-select
              v-model="currentLanguage"
              class="settings-control language-select"
              popper-class="settings-select-dropdown"
            >
              <el-option
                v-for="lang in languages"
                :key="lang.value"
                :label="lang.label"
                :value="lang.value"
              />
            </el-select>
          </el-form-item>
        </el-form>
        <el-form
          v-else-if="tab.name === 'appearance'"
          :model="settings"
          label-width="172px"
          class="settings-form"
          label-position="right"
        >
          <el-form-item :label="$t('settings.theme')" class="form-item">
            <el-radio-group v-model="settings.theme" class="theme-group">
              <el-radio value="light" class="theme-radio">
                <div class="theme-option">
                  <el-icon><Sunny /></el-icon>
                  <span>{{ $t('settings.themeLight') }}</span>
                </div>
              </el-radio>
              <el-radio value="dark" class="theme-radio">
                <div class="theme-option">
                  <el-icon><Moon /></el-icon>
                  <span>{{ $t('settings.themeDark') }}</span>
                </div>
              </el-radio>
              <el-radio value="auto" class="theme-radio">
                <div class="theme-option">
                  <el-icon><Monitor /></el-icon>
                  <span>{{ $t('settings.themeAuto') }}</span>
                </div>
              </el-radio>
            </el-radio-group>
          </el-form-item>
          <el-form-item :label="$t('settings.palette')" class="form-item">
            <el-radio-group v-model="settings.palette" class="palette-group">
              <el-radio v-for="palette in appearancePalettes" :key="palette" :value="palette" class="palette-radio">
                <span class="palette-preview" :data-palette="palette" aria-hidden="true">
                  <span class="palette-preview-panel">
                    <span class="palette-preview-selection"></span>
                    <span class="palette-preview-action"></span>
                  </span>
                </span>
                <span>{{ $t('settings.palettes.' + palette) }}</span>
              </el-radio>
            </el-radio-group>
          </el-form-item>
        </el-form>
        <el-form
          v-else-if="tab.name === 'svn'"
          :model="settings"
          label-width="172px"
          class="settings-form"
          label-position="right"
        >
          <el-form-item :label="$t('settings.svnPath')" class="form-item">
            <el-input
              v-model="settings.svnPath"
              :placeholder="$t('settings.svnPathPlaceholder')"
              class="settings-control settings-path-input"
              clearable
              @change="handleSvnPathChange"
            >
              <template #prefix>
                <el-icon><Folder /></el-icon>
              </template>
            </el-input>
          </el-form-item>

          <el-form-item :label="$t('settings.encoding')" class="form-item">
            <el-select
              v-model="settings.encoding"
              class="settings-control"
              popper-class="settings-select-dropdown"
            >
              <el-option label="UTF-8" value="utf-8" />
              <el-option label="GBK" value="gbk" />
              <el-option label="GB2312" value="gb2312" />
            </el-select>
          </el-form-item>

          <el-form-item :label="$t('settings.gitignore')" class="form-item">
            <el-switch v-model="settings.gitignoreEnabled" @change="handleGitignoreChange" />
            <span class="form-item-hint">{{ $t('settings.gitignoreHint') }}</span>
          </el-form-item>

          <el-form-item :label="$t('settings.updateConflictRules')" class="form-item">
            <div class="update-conflict-options">
              <el-checkbox v-model="settings.updatePolicy.recommended">{{ $t('settings.updateRecommended') }}</el-checkbox>
              <el-checkbox v-model="settings.updatePolicy.mergeSamePathAdds">{{ $t('settings.updateMergeAdds') }}</el-checkbox>
              <el-checkbox v-model="settings.updatePolicy.adoptUnversioned">{{ $t('settings.updateAdoptUnversioned') }}</el-checkbox>
            </div>
            <span class="form-item-hint">{{ $t('settings.updateConflictRulesHint') }}</span>
          </el-form-item>

          <el-form-item :label="$t('conflictRules.title')" class="form-item">
            <ConflictRuleEditor :workspace="workspaceStore.currentPath" />
          </el-form-item>

          <el-form-item :label="$t('settings.hideUnstagedBinaries')" class="form-item">
            <el-switch v-model="settings.hideUnstagedBinaries" />
            <span class="form-item-hint">{{ $t('settings.hideUnstagedBinariesHint') }}</span>
          </el-form-item>

          <el-form-item :label="$t('settings.autoDeleteMissingOnCommit')" class="form-item">
            <el-switch v-model="settings.autoDeleteMissingOnCommit" />
            <span class="form-item-hint">{{ $t('settings.autoDeleteMissingOnCommitHint') }}</span>
          </el-form-item>
        </el-form>
        <ToolSettings v-else-if="tab.name === 'tools'" />
        <div v-else class="about-section">
          <div class="about-brand">
            <img class="about-brand-icon" src="/forksvn.svg" width="128" height="128" alt="" />
            <h2 class="about-wordmark">Fork<span class="about-wordmark-accent">SVN</span></h2>
          </div>
          <footer class="about-version">
            <span class="about-version-number">
              <span>{{ $t('common.version') }}</span>
              <el-tag size="small" type="primary">{{ appVersion }}</el-tag>
            </span>
            <el-button size="small" type="primary" :loading="checkingDownload" @click="startUpdateDownload">
              {{ $t('appUpdate.download') }}
            </el-button>
            <el-button size="small" link @click="showReleasePage">
              {{ $t('appUpdate.releases') }}
            </el-button>
          </footer>
        </div>
      </section>
    </div>
    <p v-if="activeTab !== 'about' && activeTab !== 'svn'" class="preferences-hint">{{ $t('settings.appliedImmediately') }}</p>
  </div>
</template>

<script setup lang="ts">
import ToolSettings from '@/components/ToolSettings.vue'
import ConflictRuleEditor from '@/components/ConflictRuleEditor.vue'
import { computed, onMounted, ref, useId } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus/es/components/message/index'
import { useWorkspaceStore } from '@/stores/workspace'
import { configureSvnExecutable } from '@/api/svn'
import { useLocale } from '@/composables/useLocale'
import { appearancePalettes, useSettings } from '@/composables/useSettings'
import { useWorkspace } from '@/composables/useWorkspace'
import { appVersion, downloadUpdate, openReleasePage } from '@/utils/appRelease'

const { t } = useI18n()
const preferenceId = useId()
const activeTab = ref('general')
const preferenceTabs = [
  { name: 'general', label: 'settings.general' },
  { name: 'appearance', label: 'settings.appearance' },
  { name: 'svn', label: 'settings.svnSettings' },
  { name: 'tools', label: 'experience.externalMerge' },
  { name: 'about', label: 'nav.about' },
]
function handleTabKeydown(event: KeyboardEvent, index: number) {
  let next = index
  if (event.key === 'ArrowRight') next = (index + 1) % preferenceTabs.length
  else if (event.key === 'ArrowLeft')
    next = (index + preferenceTabs.length - 1) % preferenceTabs.length
  else if (event.key === 'Home') next = 0
  else if (event.key === 'End') next = preferenceTabs.length - 1
  else return
  event.preventDefault()
  activeTab.value = preferenceTabs[next].name
  const tablist = (event.currentTarget as HTMLElement).parentElement
  ;(tablist?.children[next] as HTMLElement)?.focus()
}
const { setLocale } = useLocale()
const { settings } = useSettings()
const workspaceStore = useWorkspaceStore()
const { refreshStatusAfterMutation } = useWorkspace()
const checkingDownload = ref(false)
async function startUpdateDownload() {
  checkingDownload.value = true
  try {
    if (await downloadUpdate()) ElMessage.success(t('appUpdate.installHint'))
    else ElMessage.info(t('appUpdate.upToDate'))
  } catch (error) {
    ElMessage.error(t('appUpdate.downloadFailed', { error: String(error) }))
  } finally {
    checkingDownload.value = false
  }
}

async function showReleasePage() {
  try {
    await openReleasePage()
  } catch (error) {
    ElMessage.error(t('appUpdate.openFailed', { error: String(error) }))
  }
}

const languages = computed(() => [
  { label: t('language.zhCN'), value: 'zh-CN' },
  { label: t('language.zhTW'), value: 'zh-TW' },
  { label: t('language.jaJP'), value: 'ja-JP' },
  { label: t('language.koKR'), value: 'ko-KR' },
  { label: t('language.enUS'), value: 'en-US' },
])

const currentLanguage = computed({
  get: () => settings.language,
  set: (val: string) => setLocale(val),
})

const handleGitignoreChange = () => {
  void refreshStatusAfterMutation()
}

const handleSvnPathChange = async (value: string) => {
  try {
    const version = await configureSvnExecutable(value)
    ElMessage.success(t('settings.svnPathApplied', { version }))
  } catch (err) {
    ElMessage.error(t('settings.svnPathInvalid', { error: String(err) }))
  }
}

onMounted(() => {
  setLocale(settings.language)
})
</script>

<style scoped>
.settings-view {
  display: flex;
  flex-direction: column;
  min-width: 0;
  color: var(--md-sys-color-on-surface);
}
.preferences-tabs {
  display: flex;
  gap: 4px;
  border-radius: var(--workbench-frame-radius);
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
  overflow-x: auto;
  flex-shrink: 0;
}
.preferences-tabs button {
  border: 0;
  border-radius: var(--workbench-control-radius);
  margin: 2px;
  background: none;
  color: var(--md-sys-color-on-surface-variant);
  padding: 7px 12px;
  white-space: nowrap;
  font: inherit;
  cursor: pointer;
}
.preferences-tabs button:hover {
  background: var(--md-sys-state-hover);
}
.preferences-tabs button.active {
  color: var(--md-sys-color-on-primary-container);
  background: var(--workbench-glass-sheen), var(--md-sys-color-primary-container);
  box-shadow: var(--workbench-glass-rim);
  font-weight: 600;
}
.preferences-tabs button:focus-visible {
  outline: 2px solid var(--workbench-ring);
  outline-offset: -2px;
}
.preferences-content {
  padding: 22px 8px 8px;
  min-height: 280px;
}
.preferences-content > section:focus-visible {
  outline: 1px solid var(--md-sys-color-outline);
  outline-offset: 4px;
}
.settings-form :deep(.el-form-item) {
  margin-bottom: 16px;
}
.settings-form :deep(.el-form-item__label) {
  line-height: 1.35;
  align-items: center;
  padding-right: 16px;
  min-height: 30px;
}
.settings-form :deep(.el-form-item__content) {
  min-width: 0;
  line-height: 1.5;
}
.settings-control {
  width: 100%;
  max-width: 360px;
}
.form-item-hint {
  display: block;
  flex-basis: 100%;
  margin-top: 4px;
  color: var(--md-sys-color-on-surface-variant);
  font-size: var(--app-font-size-xs);
  line-height: 1.6;
}
.update-conflict-options {
  display: flex;
  flex-direction: column;
  width: 100%;
}
.update-conflict-options :deep(.el-checkbox) {
  height: auto;
  min-height: 30px;
  margin-right: 0;
}
.update-conflict-options :deep(.el-checkbox__label) {
  white-space: normal;
}
.theme-group {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.theme-radio {
  margin-right: 0;
  padding-inline: 8px;
  border-radius: var(--app-radius-full);
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
}
.theme-radio:hover {
  background: var(--md-sys-state-hover);
}
.theme-radio.is-checked {
  background: var(--workbench-glass-sheen), var(--md-sys-color-primary-container);
  box-shadow: var(--workbench-glass-rim);
}
.theme-radio:has(:focus-visible) {
  box-shadow: var(--workbench-focus);
}
.theme-option {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.palette-group {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(100%, 132px), 1fr));
  gap: 8px;
  width: 100%;
}
.palette-radio {
  display: flex;
  height: auto;
  min-width: 0;
  margin: 0;
  padding: 7px 8px;
  border: 1px solid transparent;
  border-radius: var(--workbench-control-radius);
  background: var(--workbench-glass-control);
  box-shadow: var(--workbench-glass-rim);
}
.palette-radio:hover {
  background: var(--workbench-glass-hover);
}
.palette-radio.is-checked {
  border-color: var(--workbench-ring);
  background: var(--workbench-glass-selected);
}
.palette-radio:has(:focus-visible) {
  outline: 2px solid var(--workbench-ring);
  outline-offset: 2px;
}
.palette-radio :deep(.el-radio__label) {
  display: grid;
  gap: 5px;
  flex: 1;
  min-width: 0;
  white-space: normal;
  overflow-wrap: anywhere;
  line-height: 1.35;
}
.palette-radio.is-checked :deep(.el-radio__label) {
  color: var(--md-sys-color-on-primary-container);
}
.palette-preview {
  display: block;
  height: 29px;
  padding: 4px 4px 4px 16%;
  border: 1px solid var(--md-sys-color-outline);
  border-radius: var(--app-radius-sm);
  background: var(--palette-stage);
}
.palette-preview-panel {
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 100%;
  gap: 3px;
  padding-inline: 4px;
  border-radius: var(--app-radius-xs);
  background: var(--palette-panel);
}
.palette-preview-selection {
  width: 52%;
  height: 7px;
  border-radius: var(--app-radius-xs);
  background: var(--palette-selection);
}
.palette-preview-action {
  width: 25%;
  height: 7px;
  border-radius: var(--app-radius-full);
  background: var(--palette-primary);
}
.preferences-hint {
  margin: 8px 8px 0;
  padding-top: 12px;
  border-top: 1px solid var(--md-sys-color-outline-variant);
  color: var(--md-sys-color-on-surface-variant);
  font-size: var(--app-font-size-xs);
}
.about-section {
  container-type: inline-size;
  display: grid;
  grid-template-rows: 1fr auto;
  gap: 20px;
  min-height: 300px;
}
.about-brand {
  box-sizing: border-box;
  display: flex;
  align-items: center;
  justify-content: center;
  place-self: center;
  width: min(100%, 560px);
  gap: clamp(8px, 3cqi, 22px);
}
.about-brand-icon {
  display: block;
  flex: none;
  width: clamp(42px, 25%, 148px);
  height: auto;
}
.about-wordmark {
  margin: 0;
  color: var(--md-sys-color-on-surface);
  font-family: "Segoe UI", Arial, sans-serif;
  font-size: clamp(26px, 11.5cqi, 78px);
  font-style: italic;
  font-weight: 800;
  line-height: 1.1;
  letter-spacing: -.045em;
  white-space: nowrap;
  user-select: text;
}
.about-wordmark-accent {
  --brand-blue: light-dark(#155ac8, #279aff);
  --brand-teal: light-dark(#007b75, #27d8c2);
  padding-inline-end: .06em;
  background-image: linear-gradient(100deg,
    color-mix(in srgb, var(--brand-blue) 82%, var(--md-sys-color-primary)),
    color-mix(in srgb, var(--brand-teal) 82%, var(--md-sys-color-primary)));
  background-clip: text;
  color: transparent;
}
@media (forced-colors: active) {
  .about-wordmark-accent {
    background: none;
    color: CanvasText;
  }
}
.about-version {
  display: flex;
  align-items: center;
  justify-content: center;
  flex-wrap: wrap;
  gap: 6px 12px;
  padding: 12px 0 4px;
  border-top: 1px solid var(--md-sys-color-outline-variant);
}
.about-version-number {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
@media (max-width: 600px) {
  .preferences-content {
    padding: 16px 0 4px;
  }
  .preferences-tabs button {
    padding: 9px 10px;
  }
  .settings-form :deep(.el-form-item) {
    display: block;
  }
  .settings-form :deep(.el-form-item__label) {
    display: block;
    width: auto !important;
    text-align: left;
    padding-bottom: 6px;
  }
}
</style>
