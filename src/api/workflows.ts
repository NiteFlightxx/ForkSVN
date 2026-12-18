import { invoke } from '@tauri-apps/api/core'
import type { WorkspaceStatusPatch } from '@/api/svn'

export interface Identity { root: string; uuid: string; url: string; repositoryRoot: string; revision: number; depth: string }
export interface RepositoryEntry { name: string; url: string; kind: string }
export interface OperationPlan { id: string; kind: string; identity: Identity; source: string; sourceRevision: number; revision: number; revisions?: number[]; fingerprint: string; preview: string; localChanges?: string[] }
export interface Outcome { id: string; kind: string; root: string; output: string; error: string | null; conflicts: string[]; identity: Identity | null; created: number; status?: WorkspaceStatusPatch | null }
export interface ConflictSource { url: string; revision: number; kind: string }
export interface ConflictSummary { nodeKind: string; schedule: string; exists: boolean; localKind: string; operation: string; action: string; reason: string; base: ConflictSource | null; incoming: ConflictSource | null }
export interface Conflict { path: string; kind: string; details: string; versions: { side: string; path: string; size: number; text: string | null }[]; summary?: ConflictSummary | null }
export interface ConflictChildren { entries: { name: string; kind: string }[]; truncated: boolean }
export interface ConflictDetail { identity: Identity; conflict: Conflict | null }
export interface AssetNode { path: string; status: string; directory: boolean; size: number; workingHash: string | null; baseHash: string | null }
export interface AssetStash { version: number; id: string; name: string; createdAt: string; identity: Identity; phase: string; warning: string | null; nodes: AssetNode[]; legacy?: Record<string, unknown> | null }
export interface Collision { path: string; currentHash: string | null }
export const repositoryIdentity = (path: string) => invoke<Identity>('repository_identity', { path })
export const repositoryBranch = (path: string, url: string) => invoke<RepositoryEntry>('repository_branch', { path, url })
export const repositoryList = (path: string, url: string) => invoke<RepositoryEntry[]>('repository_list', { path, url })
export const repositoryPreview = (path: string, source: string, revision?: number) => invoke<OperationPlan>('repository_preview', { path, source, revision })
export const repositoryBranchMergePreview = (path: string, source: string, expectedUrl: string) =>
  invoke<OperationPlan>('repository_branch_merge_preview', { path, source, expectedUrl })
export const historyMergePreview = (path: string, source: string, revisions: number[], reverse: boolean, expectedUrl: string) => invoke<OperationPlan>('repository_history_merge_preview', { path, source, revisions, reverse, expectedUrl })
export const repositoryExecute = (planId: string) => invoke<Outcome>('repository_execute', { planId })
export const repositoryUndo = (operationId: string) => invoke<Outcome>('repository_undo', { operationId })
export const repositoryConflicts = (path: string) => invoke<Conflict[]>('repository_conflicts', { path })
export const workspaceDiffSelection = (path: string, files: string[]) =>
  invoke<Record<string, string>>('workspace_diff_selection', { path, files })
export const repositoryConflictDetail = (path: string, file: string) => invoke<ConflictDetail>('repository_conflict_detail', { path, file })
export const repositoryConflictDetails = (path: string, files: string[]) =>
  invoke<{ identity: Identity; conflicts: Conflict[]; missing: string[]; failures: Record<string, string> }>(
    'repository_conflict_details', { path, files }
  )
export const conflictChildren = (path: string, file: string, side: 'local' | 'incoming') => invoke<ConflictChildren>('conflict_children', { path, file, side })
export const repositoryResolve = (path: string, file: string, strategy: string, expectedUrl: string) => invoke<Outcome>('repository_resolve', { path, file, strategy, expectedUrl })
export const repositoryResolveSelected = (path: string, files: string[], strategy: string, expectedUrl: string) =>
  invoke<{ resolved: string[]; failures: Record<string, string>; status: WorkspaceStatusPatch | null }>(
    'repository_resolve_selected', { path, files, strategy, expectedUrl }
  )
export interface TreeResolutionPreview {
  mode: 'delete' | 'restore' | 'restoreReplacement' | 'manual' | 'moved' | 'unknown' | 'mergeDelete'
  revision: number
  url: string
  kind: string
  movedTo: string | null
  nodes: { path: string; kind: string; bytes: number }[]
  incomingNodes: { name: string; kind: string }[]
  keepable: string[]
  recreated: { deleted: number; added: number } | null
  oldOnly: string[]
  fingerprint: string
}
export interface TreeResolutionResult {
  file: string
  output: string
  error: string | null
  recovery: string | null
  status: WorkspaceStatusPatch | null
}
export const previewTreeResolution = (workspace: string, file: string) =>
  invoke<TreeResolutionPreview>('preview_tree_resolution', { workspace, file })
export const previewTreeResolutions = (workspace: string, files: string[]) =>
  invoke<{ file: string; preview: TreeResolutionPreview | null; error: string | null }[]>(
    'preview_tree_resolutions', { workspace, files }
  )
export const executeTreeResolution = (
  workspace: string,
  selections: { file: string; fingerprint: string; keep: string[] }[]
) => invoke<TreeResolutionResult[]>('execute_tree_resolution', { workspace, selections })
export interface TreeRecoveryRecord {
  id: string
  workspace: string
  branch: string
  path: string
  mode: string
  revision: number
  phase: string
  created: number
  error: string | null
  retryable: boolean
}
export interface TreeRecoveryFile { path: string; bytes: number }
export const treeRecoveryList = (workspace: string) =>
  invoke<TreeRecoveryRecord[]>('tree_recovery_list', { workspace })
export const treeRecoveryFiles = (id: string) => invoke<TreeRecoveryFile[]>('tree_recovery_files', { id })
export const treeRecoveryFolder = (id: string) => invoke<string>('tree_recovery_folder', { id })
export const treeRecoveryDelete = (ids: string[], workspace: string) =>
  invoke<{ deleted: number; failures: { id: string; error: string }[] }>('tree_recovery_delete', { ids, workspace })
export const treeRecoveryExport = (id: string, paths: string[], destination: string) =>
  invoke<number>('tree_recovery_export', { id, paths, destination })
export const treeRecoveryRetry = (id: string, workspace: string) =>
  invoke<TreeResolutionResult>('tree_recovery_retry', { id, workspace })
type PropertyValue = { text: string; binary: boolean }
export interface PropertyResolutionPreview {
  rows: {
    name: string
    base: PropertyValue | null
    local: PropertyValue | null
    incoming: PropertyValue | null
  }[]
  fingerprint: string
}
export const previewPropertyResolution = (workspace: string, file: string) =>
  invoke<PropertyResolutionPreview>('preview_property_resolution', { workspace, file })
export const executePropertyResolution = (
  workspace: string,
  file: string,
  fingerprint: string,
  choices: { name: string; useIncoming: boolean }[]
) => invoke<Omit<TreeResolutionResult, 'file' | 'output'>>(
  'execute_property_resolution', { workspace, file, fingerprint, choices }
)
export const repositoryResolveConflictRules = (
  path: string, files: string[], expectedUrl: string
) =>
  invoke<{ resolved: string[]; failures: Record<string, string>; status: WorkspaceStatusPatch | null; verificationFailed: boolean }>(
    'repository_resolve_conflict_rules', { path, files, expectedUrl },
  )
export const matchConflictRules = (path: string, files: string[]) =>
  invoke<string[]>('match_conflict_rules', { path, files })
export interface ConflictRuleLists {
  local: string[]
  incoming: string[]
  manual: string[]
}
export interface ConflictRulePreview {
  decision: keyof ConflictRuleLists | 'overlap' | 'unmatched'
  matches: ConflictRuleLists
}
export const loadConflictRuleSettings = (path: string) =>
  invoke<ConflictRuleLists>('load_conflict_rule_settings', { path })
export const saveConflictRuleSettings = (path: string, lists: ConflictRuleLists) =>
  invoke<void>('save_conflict_rule_settings', { path, lists })
export const previewConflictRules = (lists: ConflictRuleLists, file: string) =>
  invoke<ConflictRulePreview>('preview_conflict_rules', { lists, file })
export const repositoryActivities = () => invoke<Record<string, unknown>[]>('repository_activities')
export const assetStashCandidates = (path: string, files: string[]) => invoke<AssetNode[]>('asset_stash_candidates', { path, files })
export const assetStashList = (path: string) => invoke<AssetStash[]>('asset_stash_list', { path })
export const assetStashCreate = (path: string, name: string, files: string[], expectedUrl: string) => invoke<AssetStash>('asset_stash_create', { path, name, files, expectedUrl })
export const assetStashCheck = (path: string, id: string) => invoke<Collision[]>('asset_stash_check', { path, id })
export const assetStashApply = (path: string, id: string, pop: boolean, overwrite: Collision[]) => invoke<AssetStash>('asset_stash_apply', { path, id, pop, overwrite })
export const assetStashDelete = (id: string) => invoke<void>('asset_stash_delete', { id })
export const assetStashExport = (id: string, destination: string) => invoke<string>('asset_stash_export', { id, destination })
export const assetStashImport = (source: string) => invoke<AssetStash>('asset_stash_import', { source })
export const assetStashMigrate = (records: unknown[]) => invoke<string[]>('asset_stash_migrate', { records })
export const assetStashPreview = (id: string, file: string) => invoke<{ path: string; base: string | null; working: string | null; size: number }>('asset_stash_preview', { id, file })
