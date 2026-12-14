<template>
  <div v-if="workspace" class="conflict-rule-editor" data-conflict-rule-editor>
    <div class="rule-toolbar">
      <el-switch v-model="enabled" :disabled="busy || !loaded"
        :aria-label="t('conflictRules.enable')" />
      <span>{{ t('conflictRules.enable') }}</span>
    </div>
    <span class="rule-hint">{{ t('conflictRules.hint') }}</span>
    <p v-if="error" class="rule-error" role="alert">{{ error }}</p>
    <el-button v-if="!loaded && error" size="small" :disabled="busy"
      @click="load">{{ t('common.retry') }}</el-button>
    <template v-if="loaded">
      <fieldset v-for="group in groups" :key="group" class="rule-group" :data-rule-group="group">
        <legend>{{ t('conflictRules.' + group) }}</legend>
        <div v-for="(_, index) in draft[group]" :key="index" class="rule-row">
          <el-input v-model="draft[group][index]" :disabled="busy" size="small"
            :aria-label="t('conflictRules.patternLabel', { group: t('conflictRules.' + group), number: index + 1 })"
            :placeholder="examples[group]" />
          <el-button size="small" :disabled="busy"
            @click="draft[group].splice(index, 1)">{{ t('conflictRules.remove') }}</el-button>
        </div>
        <div class="rule-toolbar">
          <el-button size="small" :disabled="busy"
            @click="draft[group].push('')">{{ t('conflictRules.add') }}</el-button>
          <el-button size="small" :disabled="busy"
            @click="chooseFolder(group)">{{ t('conflictRules.chooseFolder') }}</el-button>
        </div>
      </fieldset>
      <div class="rule-row rule-preview">
        <el-input v-model="previewPath" size="small" :disabled="busy"
          :aria-label="t('conflictRules.previewPath')" :placeholder="t('conflictRules.previewPath')"
          @keydown.enter.prevent="runPreview" />
        <el-button size="small" :disabled="busy || !previewPath.trim()"
          @click="runPreview">{{ t('conflictRules.preview') }}</el-button>
      </div>
      <div v-if="preview" class="rule-preview-result" role="status">
        <strong>{{ t('conflictRules.decision', { result: t('conflictRules.' + preview.decision) }) }}</strong>
        <div v-for="group in groups" :key="group">
          <span v-if="preview.matches[group].length">
            {{ t('conflictRules.' + group) }} · <code>{{ preview.matches[group].join(', ') }}</code>
          </span>
        </div>
        <div class="rule-hint">{{ t('conflictRules.previewHint') }}</div>
      </div>
      <div class="rule-toolbar">
        <el-button type="primary" size="small" :disabled="busy || !dirty" :loading="saving"
          @click="save">{{ t('conflictRules.save') }}</el-button>
        <span role="status" class="rule-hint">{{ dirty ? t('conflictRules.unsaved') : notice }}</span>
      </div>
    </template>
  </div>
  <span v-else class="rule-hint">{{ t('conflictRules.noWorkspace') }}</span>
</template>

<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { open } from '@tauri-apps/plugin-dialog'
import {
  type ConflictRuleLists, type ConflictRulePreview,
  loadConflictRuleSettings, previewConflictRules, saveConflictRuleSettings,
} from '@/api/workflows'
import { useSettings } from '@/composables/useSettings'
import { notifyConflictRulesChanged } from '@/composables/useAutomaticBinaryResolution'
import { useWorkflowStore } from '@/stores/workflows'
import { toWorkspaceRelativePath } from '@/utils/workspacePath'

const props = defineProps<{ workspace: string | null }>()
const groups = ['local', 'incoming', 'manual'] as const
const examples: Record<keyof ConflictRuleLists, string> = {
  local: '**/Binaries/**',
  incoming: 'Plugins/*/Generated/**/*.bin',
  manual: '**/Binaries/KeepForReview/**',
}
const empty = (): ConflictRuleLists => ({ local: [], incoming: [], manual: [] })
const { t } = useI18n()
const { settings } = useSettings()
const workflow = useWorkflowStore()
const draft = ref<ConflictRuleLists>(empty())
const saved = ref('')
const loaded = ref(false)
const pending = ref(false)
const saving = ref(false)
const busy = computed(() => pending.value || workflow.busy)
const error = ref('')
const notice = ref('')
const previewPath = ref('')
const preview = ref<ConflictRulePreview>()
const dirty = computed(() => loaded.value && JSON.stringify(draft.value) !== saved.value)
let request = 0

const enabled = computed({
  get: () => Boolean(props.workspace && settings.conflictRuleWorkspaces.includes(props.workspace)),
  set: (value: boolean) => {
    const path = props.workspace
    if (!path) return
    const workspaces = settings.conflictRuleWorkspaces.filter(entry => entry !== path)
    settings.conflictRuleWorkspaces = value ? [...workspaces, path] : workspaces
  },
})

const clean = (): ConflictRuleLists => ({
  local: draft.value.local.map(value => value.trim()).filter(Boolean),
  incoming: draft.value.incoming.map(value => value.trim()).filter(Boolean),
  manual: draft.value.manual.map(value => value.trim()).filter(Boolean),
})

async function chooseFolder(group: keyof ConflictRuleLists) {
  const path = props.workspace
  if (!path || busy.value) return
  const id = request
  pending.value = true
  error.value = ''
  try {
    const directory = await open({ directory: true, multiple: false, defaultPath: path })
    if (id !== request || typeof directory !== 'string') return
    const relative = toWorkspaceRelativePath(directory, path)
    if (relative === null) {
      error.value = t('conflictRules.outsideWorkspace')
      return
    }
    const literal = relative.replace(/[\[\]*?]/g, character => `[${character}]`)
    const pattern = literal ? `/${literal}/` : '**'
    if (!draft.value[group].includes(pattern)) draft.value[group].push(pattern)
  } catch (failure) {
    if (id === request) error.value = t('conflictRules.chooseFailed', { error: String(failure) })
  } finally {
    if (id === request) pending.value = false
  }
}

async function load() {
  const path = props.workspace
  const id = ++request
  loaded.value = false
  draft.value = empty()
  saved.value = ''
  error.value = ''
  notice.value = ''
  previewPath.value = ''
  preview.value = undefined
  saving.value = false
  pending.value = Boolean(path)
  if (!path) return
  try {
    const lists = await loadConflictRuleSettings(path)
    if (id !== request) return
    draft.value = lists
    saved.value = JSON.stringify(lists)
    loaded.value = true
  } catch (failure) {
    if (id === request) error.value = t('conflictRules.loadFailed', { error: String(failure) })
  } finally {
    if (id === request) pending.value = false
  }
}

async function save() {
  const path = props.workspace
  if (!path || busy.value || !dirty.value) return
  const id = request
  const lists = clean()
  pending.value = true
  saving.value = true
  error.value = ''
  notice.value = ''
  try {
    await saveConflictRuleSettings(path, lists)
    notifyConflictRulesChanged(path)
    if (id !== request) return
    draft.value = lists
    saved.value = JSON.stringify(lists)
    notice.value = t('conflictRules.saved')
  } catch (failure) {
    if (id === request) error.value = t('conflictRules.saveFailed', { error: String(failure) })
  } finally {
    if (id === request) {
      pending.value = false
      saving.value = false
    }
  }
}

async function runPreview() {
  const file = previewPath.value.trim()
  if (!file || busy.value) return
  const id = request
  pending.value = true
  preview.value = undefined
  error.value = ''
  try {
    const result = await previewConflictRules(clean(), file)
    if (id === request) preview.value = result
  } catch (failure) {
    if (id === request) error.value = t('conflictRules.previewFailed', { error: String(failure) })
  } finally {
    if (id === request) pending.value = false
  }
}

watch(() => props.workspace, load, { immediate: true })
watch([draft, previewPath], () => { preview.value = undefined }, { deep: true })
</script>

<style scoped>
.conflict-rule-editor {
  display: grid;
  gap: 8px;
  width: min(100%, 620px);
  min-width: 0;
}
.rule-toolbar,
.rule-row {
  display: flex;
  align-items: center;
  gap: 8px;
}
.rule-toolbar {
  flex-wrap: wrap;
}
.rule-group {
  display: grid;
  justify-items: start;
  gap: 6px;
  min-width: 0;
  margin: 0;
  padding: 6px 10px 8px;
  border: 1px solid var(--workbench-glass-edge);
  border-radius: var(--workbench-control-radius);
}
.rule-group legend {
  padding: 0 4px;
  font-weight: var(--app-font-weight-semibold);
}
.rule-row {
  width: 100%;
  min-width: 0;
}
.rule-row :deep(.el-input) {
  flex: 1;
  min-width: 0;
}
.rule-hint,
.rule-error,
.rule-preview-result {
  overflow-wrap: anywhere;
  line-height: 1.5;
}
.rule-hint {
  color: var(--md-sys-color-on-surface-variant);
  font-size: var(--app-font-size-xs);
}
.rule-error {
  margin: 0;
  color: var(--md-sys-color-error);
}
.rule-preview-result {
  padding: 8px 10px;
  border-radius: var(--workbench-control-radius);
  background: var(--md-sys-color-surface-container-low);
}
</style>
