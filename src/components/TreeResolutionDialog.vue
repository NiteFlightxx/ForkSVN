<template>
  <el-dialog
    :model-value="true"
    :title="$t(props.replacement ? 'treeResolution.replacementTitle' : 'treeResolution.title')"
    width="min(760px, 94vw)"
    :close-on-click-modal="false"
    :close-on-press-escape="!applying"
    :show-close="!applying"
    @close="emit('close')"
  >
    <p v-if="loading" role="status">{{ $t('treeResolution.checking') }}</p>
    <p v-if="applying" role="status">{{ $t('treeResolution.applying') }}</p>
    <p v-if="error" class="problem" role="alert">{{ error }}</p>
    <section v-for="row in rows" :key="row.file" class="tree-resolution-row">
      <label>
        <input
          v-if="row.preview?.fingerprint"
          v-model="selected"
          type="checkbox"
          :value="row.file"
          :disabled="applying || finished"
        />
        <strong>{{ row.file }}</strong>
      </label>
      <p v-if="row.error" class="problem">{{ row.error }}</p>
      <template v-if="row.preview">
        <p>{{ $t('treeResolution.' + row.preview.mode) }}</p>
        <p v-if="row.preview.revision">
          r{{ row.preview.revision }} · {{ row.preview.url }}
        </p>
        <p v-if="row.preview.movedTo">{{ row.preview.movedTo }}</p>
        <p v-if="row.preview.recreated">
          {{ $t('appFlow.recreated', row.preview.recreated) }}
        </p>
        <details v-if="row.preview.oldOnly.length">
          <summary>{{ $t('appFlow.oldOnly', { count: row.preview.oldOnly.length }) }}</summary>
          <ul class="affected"><li v-for="name in row.preview.oldOnly" :key="name">{{ name }}</li></ul>
        </details>
        <details v-if="row.preview.nodes.length">
          <summary>{{ $t('treeResolution.affected', { count: row.preview.nodes.length }) }}</summary>
          <ul class="affected">
            <li v-for="node in row.preview.nodes" :key="node.path">
              {{ node.path }}{{ node.kind === 'dir' ? '/' : '' }}
              <span v-if="row.keep.includes(node.path)"> · {{ $t('treeResolution.kept') }}</span>
            </li>
          </ul>
        </details>
        <details v-if="row.preview.keepable.length">
          <summary>{{ $t('treeResolution.keepLocalFiles') }}</summary>
          <ul class="affected">
            <li v-for="file in row.preview.keepable" :key="file">
              <label><input v-model="row.keep" type="checkbox" :value="file" :disabled="applying || finished" />{{ file }}</label>
            </li>
          </ul>
        </details>
        <details v-if="row.preview.incomingNodes.length">
          <summary>{{ $t('treeResolution.incomingNodes', { count: row.preview.incomingNodes.length }) }}</summary>
          <ul class="affected">
            <li v-for="node in row.preview.incomingNodes" :key="node.name">
              {{ node.name }}{{ node.kind === 'dir' ? '/' : '' }}
            </li>
          </ul>
        </details>
      </template>
      <template v-if="results.get(row.file)">
        <p v-if="results.get(row.file)?.error" class="problem">{{ results.get(row.file)?.error }}</p>
        <p v-else>{{ $t('treeResolution.verified') }}</p>
        <el-button v-if="results.get(row.file)?.recovery" size="small" @click="openRecovery(row.file)">
          {{ $t('treeResolution.recovery') }}
        </el-button>
        <el-button v-if="results.get(row.file)?.recovery" size="small" @click="reviewRecovery(row.file)">
          {{ $t('appFlow.operationDetails') }}
        </el-button>
      </template>
      <p v-else-if="finished && attempted.has(row.file)" class="problem">
        {{ $t('treeResolution.notRun') }}
      </p>
    </section>
    <template #footer>
      <el-button :disabled="applying" @click="emit('close')">{{ $t('common.close') }}</el-button>
      <el-button
        v-if="!finished"
        :disabled="loading || applying || flow.busy || !current()"
        @click="load"
      >{{ $t('menu.refresh') }}</el-button>
      <el-button
        v-if="!finished && selected.length"
        type="danger"
        :disabled="loading || applying || flow.busy || !current()"
        @click="apply"
      >{{ $t('treeResolution.apply', { count: selected.length }) }}</el-button>
    </template>
  </el-dialog>
</template>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import {
  executeTreeResolution,
  previewTreeResolutions,
  type TreeResolutionPreview,
  type TreeResolutionResult,
} from '@/api/workflows'
import { openWorkspaceTarget } from '@/api/svn'
import { useWorkspace } from '@/composables/useWorkspace'
import { useWorkspaceStore } from '@/stores/workspace'
import { useWorkflowStore } from '@/stores/workflows'

const props = defineProps<{ workspace: string; branch: string; files: string[]; replacement?: boolean }>()
const emit = defineEmits<{ close: []; applied: [paths: string[]] }>()
const { t } = useI18n()
const router = useRouter()
const workspace = useWorkspaceStore()
const flow = useWorkflowStore()
const rows = ref<{ file: string; preview?: TreeResolutionPreview; error?: string; keep: string[] }[]>([])
const selected = ref<string[]>([])
const results = ref(new Map<string, TreeResolutionResult>())
const attempted = ref(new Set<string>())
const loading = ref(false)
const applying = ref(false)
const finished = ref(false)
const error = ref('')
let disposed = false

function current() {
  return !disposed && workspace.currentPath === props.workspace && workspace.svnInfo?.url === props.branch
}

async function load() {
  if (loading.value || applying.value || !current()) return
  loading.value = true
  rows.value = []
  selected.value = []
  error.value = ''
  try {
    const previews = await previewTreeResolutions(props.workspace, [...new Set(props.files)])
    if (!current()) return
    rows.value = previews.map(({ file, preview, error }) => ({
      file, preview: preview ?? undefined, error: error ?? undefined, keep: [],
    }))
  } catch (e) {
    if (current()) error.value = String(e)
  } finally {
    loading.value = false
  }
}

async function apply() {
  if (loading.value || applying.value || finished.value || !current()) return
  const choices = rows.value.flatMap(({ file, preview, keep }) =>
    preview?.fingerprint && selected.value.includes(file)
      ? [{ file, fingerprint: preview.fingerprint, keep: [...keep] }]
      : []
  )
  if (!choices.length) return
  applying.value = true
  error.value = ''
  attempted.value = new Set(choices.map(({ file }) => file))
  try {
    await flow.perform(t(props.replacement ? 'treeResolution.replacementTitle' : 'treeResolution.title'), async () => {
      const applied = await executeTreeResolution(props.workspace, choices)
      finished.value = true
      for (const result of applied) {
        results.value.set(result.file, result)
      }
      const patches = applied.flatMap(result => result.status ? [result.status] : [])
      const first = patches[0]
      if (current() && applied.length) {
        const combined = patches.length === applied.length && first
          ? {
              ...first,
              paths: [...new Set(patches.flatMap(patch => patch.paths))],
              subtrees: [...new Set(patches.flatMap(patch => patch.subtrees))],
              entries: [...new Map(patches.flatMap(patch => patch.entries.map(entry => [entry.path, entry] as const))).values()],
            }
          : null
        if (!(await useWorkspace().applyStatusPatch(combined))) flow.refreshWarning = true
      }
      if (current()) emit('applied', applied.filter((result) => !result.error).map((result) => result.file))
      const failure = applied.find((result) => result.error)
      return {
        error: failure?.error,
        output: applied.map(({ file, output, recovery }) => [file, output, recovery].filter(Boolean).join('\n')).join('\n'),
      }
    }, true, false)
  } catch (e) {
    error.value = String(e)
    selected.value = []
  } finally {
    applying.value = false
  }
}

async function openRecovery(file: string) {
  const folder = results.value.get(file)?.recovery
  if (!folder) return
  try {
    await openWorkspaceTarget(folder, 'explorer')
  } catch (e) {
    error.value = String(e)
  }
}

function reviewRecovery(file: string) {
  const id = results.value.get(file)?.recovery?.split(/[\\/]/).pop()
  if (!id) return
  emit('close')
  void router.push({ name: 'recovery', query: { id } })
}

onMounted(load)
onBeforeUnmount(() => { disposed = true })
</script>

<style scoped>
.tree-resolution-row {
  border: 1px solid var(--md-sys-color-outline-variant);
  border-radius: 8px;
  padding: 12px;
  margin-block: 8px;
  overflow-wrap: anywhere;
}
.tree-resolution-row label {
  display: flex;
  align-items: start;
  gap: 8px;
}
.tree-resolution-row p {
  margin-block: 6px;
}
.affected {
  max-height: 160px;
  overflow: auto;
}
.problem {
  color: var(--md-sys-color-error);
  white-space: pre-wrap;
}
</style>
