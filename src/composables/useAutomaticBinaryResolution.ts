import { reactive, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useWorkspaceStore } from '@/stores/workspace'
import { useWorkflowStore } from '@/stores/workflows'
import { useWorkspace } from '@/composables/useWorkspace'
import { useSettings } from '@/composables/useSettings'
import { matchConflictRules, repositoryResolveConflictRules } from '@/api/workflows'

const BATCH_SIZE = 8
const rulesRevisions = reactive(new Map<string, number>())

export function notifyConflictRulesChanged(path: string) {
  rulesRevisions.set(path, (rulesRevisions.get(path) ?? 0) + 1)
}

// Mount once in the main layout. Read-only status commands remain read-only.
export function useAutomaticBinaryResolution() {
  const workspace = useWorkspaceStore()
  const flow = useWorkflowStore()
  const { settings } = useSettings()
  const { applyStatusPatch, refreshStatusIfStale } = useWorkspace()
  const { t } = useI18n()
  const attempted = new Set<string>()
  let attemptScope = ''
  const running = ref(false)
  let disposed = false
  const stop = watch(
    () => [
      settings.conflictRuleWorkspaces,
      workspace.rawStatusList,
      workspace.isLoading,
      workspace.statusIsStale,
      workspace.currentPath,
      workspace.svnInfo?.url,
      workspace.epoch,
      workspace.historyEpoch,
      rulesRevisions.get(workspace.currentPath || ''),
      flow.busy,
      running.value,
    ],
    async () => {
      const path = workspace.currentPath
      const url = workspace.svnInfo?.url
      if (!path || !settings.conflictRuleWorkspaces.includes(path)) {
        attemptScope = ''
        attempted.clear()
        return
      }
      if (
        disposed ||
        running.value ||
        flow.busy ||
        workspace.isLoading ||
        workspace.statusIsStale ||
        !url
      )
        return
      const rulesRevision = rulesRevisions.get(path)
      const scope = JSON.stringify([path, url, workspace.epoch, workspace.historyEpoch, rulesRevision])
      if (attemptScope !== scope) {
        attempted.clear()
        attemptScope = scope
      }
      const eligible = (workspace.rawStatusList || []).filter((entry) =>
        entry.status_code === 'conflicted' && entry.prop_status !== 'conflicted'
      )
      const present = new Set(eligible.map(entry => entry.path))
      for (const file of attempted) {
        if (!present.has(file)) attempted.delete(file)
      }
      const pending = eligible.filter(entry => !attempted.has(entry.path)).map(entry => entry.path)
      if (!pending.length) return
      running.value = true
      const isCurrent = () =>
        !disposed && workspace.currentPath === path && workspace.svnInfo?.url === url
      try {
        let matching: string[]
        try {
          matching = await matchConflictRules(path, pending)
        } catch (error) {
          if (isCurrent()) pending.forEach(file => attempted.add(file))
          throw error
        }
        if (!isCurrent() || rulesRevisions.get(path) !== rulesRevision ||
            flow.busy || workspace.statusIsStale || workspace.isLoading ||
            !settings.conflictRuleWorkspaces.includes(path)) return
        const matched = new Set(matching)
        for (const file of pending) if (!matched.has(file)) attempted.add(file)
        const candidates = matching.slice(0, BATCH_SIZE)
        if (!candidates.length) return
        await flow.perform(
          t('conflictActions.autoRuleTitle'),
          async () => {
            for (const file of candidates) attempted.add(file)
            const { resolved, failures, status, verificationFailed } =
              await repositoryResolveConflictRules(path, candidates, url)
            if (isCurrent()) {
              const needsRefresh = verificationFailed || (status && !(await applyStatusPatch(status)))
              if (needsRefresh && isCurrent()) {
                flow.refreshWarning = true
                workspace.setStatusIsStale(true)
                void refreshStatusIfStale(0)
              }
            }
            const errors = Object.entries(failures).map(([file, error]) => `${file}: ${error}`)
            return {
              output: [
                resolved.length
                  ? t(
                      'conflictActions.autoRuleResolved',
                      { count: resolved.length }
                    ) +
                    '\n' +
                    resolved.join('\n')
                  : '',
                ...errors,
              ]
                .filter(Boolean)
                .join('\n'),
              error: errors.length ? errors.join('\n') : null,
            }
          },
          true,
          false
        )
      } catch (error) {
        if (isCurrent()) workspace.setError(String(error))
      } finally {
        // Release the workflow gate between bounded batches so the user can
        // start an operation, or switch away and leave remaining files alone.
        if (!disposed) await new Promise(resolve => setTimeout(resolve, 75))
        running.value = false
      }
    },
    { immediate: true, flush: 'post' }
  )
  return () => {
    disposed = true
    stop()
  }
}
