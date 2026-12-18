import { computed, reactive, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus/es/components/message/index'
import { svnUpdate, svnUpdatePath, type SvnUpdateScope } from '@/api/svn'
import { useWorkspaceStore } from '@/stores/workspace'
import { useWorkflowStore } from '@/stores/workflows'
import { useWorkspace } from '@/composables/useWorkspace'
import { useSettings } from '@/composables/useSettings'
import { presentSuccessSweep } from '@/utils/successSweep'

// Shared across the toolbar and legacy update view, including when hidden.
export const svnUpdateFeedback = reactive({
  visible: false,
  running: false,
  state: 'idle' as 'idle' | 'running' | 'completed' | 'conflicts' | 'failed',
  verification: 'idle' as 'idle' | 'refreshing' | 'failed',
  workspace: '',
  branch: '',
  revision: undefined as number | undefined,
  scope: undefined as SvnUpdateScope | undefined,
  output: '',
  error: '',
  conflicts: [] as string[],
  startedAt: 0,
  finishedAt: 0,
})
let updateGeneration = 0

// Updating is a repository operation. Keep the current route and let the shared
// operation runner retain command output. Verify local state in the background
// after the native command finishes, including partially failed updates.
export function useSvnUpdate() {
  const workspace = useWorkspaceStore()
  const workflow = useWorkflowStore()
  const { settings } = useSettings()
  const { refreshStatusAfterUpdate } = useWorkspace()
  const { t } = useI18n()
  const updating = computed(() => svnUpdateFeedback.running)

  function presentUpdateSuccess(path: string, url: string, generation: number) {
    void presentSuccessSweep(
      '[data-update-sweep-origin]',
      'top',
      () => ElMessage.success(`${t('common.update')} ${t('common.success')}`),
      () => generation === updateGeneration &&
        workspace.currentPath === path && (!url || workspace.svnInfo?.url === url),
    )
  }

  // The command transcript records the original conflict. The result badge
  // follows fresh local status, including later automatic/manual resolution.
  watch(
    () => [
      workspace.rawStatusList,
      workspace.statusIsStale,
      workspace.isLoading,
      svnUpdateFeedback.running,
    ],
    () => {
      if (
        svnUpdateFeedback.running ||
        svnUpdateFeedback.state !== 'conflicts' ||
        svnUpdateFeedback.workspace !== workspace.currentPath ||
        svnUpdateFeedback.branch !== workspace.svnInfo?.url ||
        workspace.statusIsStale ||
        workspace.isLoading ||
        !workspace.rawStatusList
      )
        return
      const target = svnUpdateFeedback.scope?.target
      svnUpdateFeedback.conflicts = workspace.rawStatusList
        .filter((item) => !target || item.path === target || item.path.startsWith(target + '/'))
        .filter((item) => item.status_code === 'conflicted' || item.prop_status === 'conflicted')
        .map((item) => item.path)
      if (!svnUpdateFeedback.conflicts.length) {
        svnUpdateFeedback.state = 'completed'
        presentUpdateSuccess(svnUpdateFeedback.workspace, svnUpdateFeedback.branch, updateGeneration)
      }
    }
  )

  async function updateWorkspace(revision?: number, scope?: SvnUpdateScope) {
    const path = workspace.currentPath
    const url = workspace.svnInfo?.url || ''
    if (!path || workspace.isLoading || workflow.busy || updating.value ||
      (scope && (revision === undefined || !url))) return
    const policy = settings.updatePolicy
    const generation = ++updateGeneration
    const isCurrent = () =>
      workspace.currentPath === path && (!url || workspace.svnInfo?.url === url)
    async function verifyLocalStatus(path: string) {
      if (isCurrent()) svnUpdateFeedback.verification = 'refreshing'
      let refreshed = false
      try {
        refreshed = await refreshStatusAfterUpdate(path, url)
      } catch (error) {
        if (generation === updateGeneration && isCurrent()) workspace.setError(String(error))
      } finally {
        if (generation === updateGeneration)
          svnUpdateFeedback.verification =
            !refreshed && isCurrent() && workspace.statusIsStale ? 'failed' : 'idle'
      }
    }
    Object.assign(svnUpdateFeedback, {
      visible: true,
      running: true,
      state: 'running',
      verification: 'idle',
      workspace: path,
      branch: url,
      revision,
      scope,
      output: '',
      error: '',
      conflicts: [],
      startedAt: Date.now(),
      finishedAt: 0,
    })
    if (!scope) workspace.updateResidue = null
    else if (workspace.updateResidue?.workspace === path && workspace.updateResidue.branch === url) {
      workspace.updateResidue.paths = workspace.updateResidue.paths
        .filter((item) => item !== scope.target && !item.startsWith(scope.target + '/'))
    }
    const stopOutput = watch(
      () => workflow.commandOutput,
      (output) => {
        svnUpdateFeedback.output = output || ''
      },
      { flush: 'sync' }
    )
    try {
      const result = await workflow.perform(
        t(scope ? 'historyMenu.updatePathRevision' : 'menu.update'),
        async () => {
          try {
            return scope && revision !== undefined
              ? await svnUpdatePath(path, revision, url, scope, policy)
              : await svnUpdate(path, revision, revision === undefined ? undefined : url, policy)
          } finally {
            // Do not make a successful SVN command wait for full working-copy
            // verification. The existing list remains visible but marked stale.
            void verifyLocalStatus(path)
          }
        },
        true,
        false
      )
      svnUpdateFeedback.output = result.output || svnUpdateFeedback.output
      svnUpdateFeedback.conflicts = result.conflicts || []
      svnUpdateFeedback.error = result.error || ''
      svnUpdateFeedback.state =
        result.error || result.success === false
          ? 'failed'
          : result.conflicts?.length
            ? 'conflicts'
            : 'completed'
      if (!isCurrent()) return
      if (result.remaining_deleted_paths?.length) {
        const residue = workspace.updateResidue
        const existing = scope && residue?.workspace === path && residue.branch === url ? residue.paths : []
        workspace.updateResidue = {
          workspace: path, branch: url, paths: [...new Set([...existing, ...result.remaining_deleted_paths])],
        }
      }
      if (svnUpdateFeedback.state === 'failed')
        workspace.setError(svnUpdateFeedback.error || t('updateProgress.failed'))
      else if (result.conflicts?.length) ElMessage.warning(t('update.conflictsTitle'))
      else if (!workflow.refreshWarning) presentUpdateSuccess(path, url, generation)
      return result
    } catch (error) {
      svnUpdateFeedback.state = 'failed'
      svnUpdateFeedback.error = String(error)
      if (isCurrent()) workspace.setError(String(error))
    } finally {
      stopOutput()
      svnUpdateFeedback.running = false
      svnUpdateFeedback.finishedAt = Date.now()
    }
  }

  return { updateWorkspace, updating }
}
