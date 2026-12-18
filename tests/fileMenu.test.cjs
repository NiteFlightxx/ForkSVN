const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const vue = require('vue')
const compile = source => ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 } }).outputText
function load(path) { const context = { exports: {} }; vm.runInNewContext(compile(fs.readFileSync(path, 'utf8')), context); return context.exports }
const tree = load('src/utils/changeTree.ts')
const workspacePaths = load('src/utils/workspacePath.ts')
const stagingUtils = load('src/utils/staging.ts')
const changeSelection = load('src/utils/changeSelection.ts')
const { fitMenu } = load('src/utils/fileMenu.ts')
const entry = (path, status_code = 'modified') => ({ path, status_code, prop_status: 'none' })

function harness(options = {}) {
  const files = [entry('Content/A.txt'), entry('Content/B.txt'), entry('Source/Game.cpp')]
  const workspace = vue.reactive({ currentPath: '/wc', svnInfo: { url: 'file:///repo/dev' }, statusList: files, statusIsStale: false, setError() {} })
  const calls = [], messages = []
  const route = vue.reactive({ name: 'workspace', query: {} })
  const settings = vue.reactive({ hideUnstagedBinaries: false })
  const staging = vue.reactive({ key: vue.computed(() => stagingUtils.stagingKey(workspace.currentPath, workspace.svnInfo?.url)), paths: [], eligible: files, ready: vue.computed(() => !workspace.statusIsStale), stage: paths => calls.push(['stage', paths]), unstage: paths => calls.push(['unstage', paths]) })
  const details = { kind: 'file', exists: true, binary: false, historyUrl: 'file:///repo/dev/Content/A.txt' }
  const mocks = {
    '@/composables/useStagedCommit': { useStagedCommit: () => ({}) },
    '@/utils/successSweep': {},
    '@tauri-apps/api/core': { invoke: async () => '' },
    '@/utils/repositoryUi': { repositoryUi: () => ({}) },
    vue: { ...vue, onMounted() {}, onDeactivated() {}, onBeforeUnmount() {} },
    'vue-router': { useRoute: () => route, useRouter: () => ({ push: value => calls.push(['route', value]) }) },
    'vue-i18n': { useI18n: () => ({ t: key => key }) },
    '@/stores/workspace': { useWorkspaceStore: () => workspace }, '@/stores/staging': { useStagingStore: () => staging },
    '@/stores/commitDraft': { useCommitDraftStore: () => ({ key: 'draft', message: '' }) },
    '@/stores/workflows': { useWorkflowStore: () => options.flow || ({ busy: false, perform: async (_title, operation, mutation = true, refreshLocal = true) => { const result = await operation(); if (mutation && refreshLocal) calls.push(['refresh']); return result } }) },
    '@/api/svn': {
      workspaceItemDetails: options.details || (async () => details),
      openWorkspaceItem: async (...args) => calls.push(['open', ...args]),
      revealWorkspaceFile: async (...args) => calls.push(['reveal', ...args]),
      svnDiff: async () => ({ diff: '' }),
      previewWorkspaceDiscard: async (workspace, targets, branch, protectedFiles) => { calls.push(['preview-discard', workspace, targets, branch, protectedFiles]); return { id: 'discard-plan', nodes: targets.map(path => ({ path, remove: false })) } },
      executeWorkspaceDiscard: async id => { calls.push(['discard', id]); return { completedPaths: [], error: null } },
      cancelWorkspaceDiscard: async () => {},
      ignoreWorkspaceItem: async (...args) => calls.push(['ignore', ...args]),
      exportWorkspacePatch: async (...args) => calls.push(['patch', ...args]),
      svnWorkspaceAction: options.svnAction || (async (...args) => { calls.push(['svn', ...args]); return { output: '  SVN output  ', status: null } }),
    },
    '@tauri-apps/plugin-dialog': { save: options.save || (async () => '/export/file.patch') },
    'element-plus/es/components/message/index': { ElMessage: { error: message => messages.push(message), success() {} } },
    'element-plus/es/components/message-box/index': { ElMessageBox: { confirm: async () => calls.push(['confirm']) } },
    '@/composables/useSettings': { useSettings: () => ({ settings }) },
    '@/utils/workspacePath': workspacePaths,
    '@/composables/useWorkspace': { useWorkspace: () => ({ refreshStatusAfterMutation: async () => calls.push(['refresh']), refreshStatusAfterDiscard: async () => calls.push(['refresh']) }) },
    '@/components/ConflictResolutionDialog.vue': {}, '@/components/PanelSplitter.vue': {}, '@/components/WorkspaceChangeTree.vue': {}, '@/components/FileContextMenu.vue': {}, '@/components/CommitMessageEditor.vue': {}, '@/components/DiffViewer.vue': {}, '@/components/GlassLoading.vue': {},
    '@/utils/changeSelection': changeSelection, '@/utils/changeTree': tree, '@/utils/statusSelection': { retainedSelection: (selected, paths) => paths.includes(selected) ? selected : null },
    '@/utils/clipboard': { writeClipboardText: async path => calls.push(['copy', path]) },
  }
  const source = fs.readFileSync('src/views/WorkspaceView.vue', 'utf8').match(/<script setup lang="ts">([\s\S]*?)<\/script>/)[1]
  const context = { exports: {}, require: name => { assert.ok(name in mocks, name); return mocks[name] } }
  const scope = vue.effectScope()
  scope.run(() => vm.runInNewContext(compile(source + '\nexports.state = { openFileContextMenu, runContextAction, addUnversionedPath, fileTool, canApplyFileTool, executeFileTool, fileContextMenu, contextItems, actionBlockReason, pendingFileAction, fileActionPhase, fileQuery, filteredFiles, stagedFiles, unstagedFiles, unstagedTotal, hiddenUnstagedBinariesCount, discardTargets, handleChangeSelection, selectedFile, activePanel, conflictRequest };'), context))
  const folder = tree.buildChangeTree(files)[0].children.find(node => node.path === 'Content')
  return { ...context.exports.state, calls, messages, details, workspace, staging, route, settings, folder, file: folder.children[0], stop: () => scope.stop() }
}
const pointer = { clientX: 100, clientY: 200 }

test('file and folder menus stage the selected targets and support folder copying/stashing', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.folder, false)
  await h.runContextAction('stage')
  assert.deepEqual(Array.from(h.calls[0][1]), ['Content/A.txt', 'Content/B.txt'])
  await h.openFileContextMenu(pointer, h.folder, false)
  await h.runContextAction('copy-relative')
  assert.deepEqual(h.calls.at(-1), ['copy', 'Content'])
  await h.openFileContextMenu(pointer, h.folder, false)
  await h.runContextAction('stash')
  assert.deepEqual(Array.from(h.calls.at(-1)[1].query.files), ['Content/A.txt', 'Content/B.txt'])
  h.stop()
})

test('Staged menu unstages and file history uses the clicked file URL', async () => {
  const h = harness()
  h.staging.paths = ['Content/A.txt']
  await h.openFileContextMenu(pointer, h.file, true)
  await h.runContextAction('stage')
  assert.equal(h.calls.at(-1)[0], 'unstage')
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('history')
  assert.equal(h.calls.at(-1)[1].query.target, h.details.historyUrl)
  assert.equal(h.calls.at(-1)[1].query.workspace, '/wc')
  h.stop()
})

test('file menu Compare opens the selected file in the working-copy comparison pane', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('diff')
  assert.equal(h.selectedFile.value, 'Content/A.txt')
  assert.equal(h.activePanel.value, false)
  assert.ok(!h.calls.some(([action]) => action === 'route'))
  h.stop()
})

test('binary files disable blame and text patches; tracked files cannot use Ignore', async () => {
  const h = harness()
  h.details.binary = true
  await h.openFileContextMenu(pointer, h.file, false)
  for (const id of ['blame', 'patch', 'ignore']) assert.equal(h.contextItems.value.find(item => item.id === id).disabled, true)
  await h.runContextAction('ignore-exact')
  await h.runContextAction('patch')
  assert.equal(h.calls.length, 0)
  h.staging.eligible = []
  assert.equal(h.contextItems.value.find(item => item.id === 'stage-all').disabled, true)
  h.stop()
})

test('unversioned files use SVN Ignore and pass the branch captured by the menu', async () => {
  const h = harness()
  h.file.entry.status_code = 'unversioned'
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('ignore-extension')
  assert.deepEqual(h.calls[0], ['ignore', '/wc', 'Content/A.txt', true, 'file:///repo/dev'])
  assert.equal(h.calls[1][0], 'refresh')
  h.stop()
})

test('stale menu actions and a workspace change during Save As cannot write', async () => {
  const h = harness({ save: async () => { h.workspace.currentPath = '/other'; return '/export/file.patch' } })
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('patch')
  assert.equal(h.calls.length, 0)
  h.workspace.currentPath = '/wc'
  await h.openFileContextMenu(pointer, h.file, false)
  h.workspace.statusIsStale = true
  await h.runContextAction('stage')
  assert.equal(h.calls.length, 0)
  h.stop()
})

test('late metadata cannot overwrite a newer context menu', async () => {
  let finish
  const h = harness({ details: (_workspace, path) => path.endsWith('A.txt') ? new Promise(resolve => { finish = resolve }) : Promise.resolve({ kind: 'file', exists: true, binary: true, historyUrl: null }) })
  const first = h.openFileContextMenu(pointer, h.file, false)
  await h.openFileContextMenu(pointer, h.folder.children[1], false)
  finish({ kind: 'dir', exists: true, binary: false, historyUrl: 'old' })
  await first
  assert.equal(h.fileContextMenu.path, 'Content/B.txt')
  assert.equal(h.fileContextMenu.details.binary, true)
  h.stop()
})

test('menu positioning stays inside the window near the bottom-right edge', () => {
  const fitted = fitMenu(1190, 790, 290, 430, 1200, 800)
  assert.equal(fitted.x, 902)
  assert.equal(fitted.y, 362)
})

test('folder discard previews and confirms exactly its current panel targets', async () => {
  const h = harness()
  h.staging.paths = ['Content/B.txt']
  const scopeFolder = tree.buildChangeTree([h.workspace.statusList[0]])[0].children.find(node => node.path === 'Content')
  await h.openFileContextMenu(pointer, scopeFolder, false)
  assert.equal(h.fileContextMenu.file, null)
  assert.equal(h.contextItems.value.find(item => item.id === 'discard').disabled, false)
  await h.runContextAction('discard')
  assert.equal(h.calls[0][0], 'preview-discard')
  assert.deepEqual(Array.from(h.calls[0][2]), ['Content/A.txt'])
  assert.equal(h.calls[0][3], 'file:///repo/dev')
  assert.deepEqual(Array.from(h.calls[0][4]), ['Content/B.txt', 'Source/Game.cpp'])
  assert.equal(h.calls.filter(call => call[0] === 'confirm').length, 1)
  assert.equal(h.calls.filter(call => call[0] === 'discard').length, 1)
  h.stop()
})

test('staged folder discard excludes unstaged and display-filtered paths', async () => {
  const h = harness()
  h.staging.paths = ['Content/A.txt']
  const folder = tree.buildChangeTree([h.workspace.statusList[0]])[0].children.find(node => node.path === 'Content')
  await h.openFileContextMenu(pointer, folder, true)
  await h.runContextAction('discard')
  assert.deepEqual(Array.from(h.calls[0][2]), ['Content/A.txt'])
  h.stop()
})

test('unverified status explains disabled mutations and provides an explicit refresh action', async () => {
  const h = harness()
  h.workspace.statusIsStale = true
  await h.openFileContextMenu(pointer, h.folder, false)
  for (const id of ['discard', 'stage', 'stage-all', 'stash', 'patch']) {
    const item = h.contextItems.value.find(item => item.id === id)
    assert.equal(item.disabled, true)
    assert.equal(item.title, 'fileMenu.verifyFirst')
  }
  assert.equal(h.contextItems.value.find(item => item.id === 'refresh-status').disabled, false)
  await h.runContextAction('discard')
  assert.equal(h.calls.length, 0)
  h.stop()
})

test('tree Delete dispatches directory targets and respects pending/disabled state', () => {
  const props = vue.reactive({ entries: [entry('Content/A.txt'), entry('Content/B.txt')], selectable: [], staged: false, workspaceKey: 'scope', disabled: false, actionPending: false })
  const calls = []
  const mocks = {
    vue, 'vue-i18n': { useI18n: () => ({ t: key => key }) },
    './VirtualViewport.vue': {}, '@/utils/changeSelection': changeSelection, '@/utils/changeTree': tree,
    '@/composables/useSvnStatus': {},
  }
  const source = fs.readFileSync('src/components/WorkspaceChangeTree.vue', 'utf8').match(/<script setup lang="ts">([\s\S]*?)<\/script>/)[1]
  const context = { exports: {}, defineExpose() {}, defineProps: () => props, defineEmits: () => (...args) => calls.push(args), localStorage: { getItem: () => null }, require: name => mocks[name] }
  const scope = vue.effectScope()
  scope.run(() => vm.runInNewContext(compile(source + '\nexports.actions = { navigate, rows };'), context))
  const { navigate, rows } = context.exports.actions
  const index = rows.value.findIndex(row => row.node.path === 'Content')
  const event = { key: 'Delete', preventDefault() {} }
  navigate(event, index)
  const discard = calls.filter(call => call[0] === 'discard-targets')
  assert.equal(discard.length, 1)
  assert.deepEqual(Array.from(discard[0][1]), ['Content/A.txt', 'Content/B.txt'])
  props.actionPending = true
  navigate(event, index)
  props.actionPending = false
  props.disabled = true
  navigate(event, index)
  assert.equal(calls.filter(call => call[0] === 'discard-targets').length, 1)
  scope.stop()
})


test('actual operation and discard phases explain disabled actions and release them when complete', async () => {
  const flow = vue.reactive({ busy: true, title: 'Synthetic action' })
  const h = harness({ flow })
  await h.openFileContextMenu(pointer, h.folder, false)
  assert.equal(h.actionBlockReason.value, 'fileMenu.operationBusy')
  assert.equal(h.contextItems.value.find(item => item.id === 'discard').disabled, true)
  flow.busy = false
  assert.equal(h.contextItems.value.find(item => item.id === 'discard').disabled, false)
  h.pendingFileAction.value = 'Content/A.txt'
  for (const phase of ['preview', 'confirm', 'execute', 'refresh']) {
    h.fileActionPhase.value = phase
    assert.equal(h.actionBlockReason.value, 'fileMenu.discardPhase_' + phase)
    assert.equal(h.contextItems.value.find(item => item.id === 'discard').disabled, true)
  }
  h.pendingFileAction.value = null
  assert.equal(h.actionBlockReason.value, '')
  assert.equal(h.contextItems.value.find(item => item.id === 'discard').disabled, false)
  h.stop()
})

test('compiled Vue menu renders the blocker visibly and leaves ready folder actions enabled', async () => {
  const { parse, compileScript, compileTemplate } = require('@vue/compiler-sfc')
  const { renderToString } = require('@vue/server-renderer')
  const filename = 'src/components/FileContextMenu.vue'
  const { descriptor } = parse(fs.readFileSync(filename, 'utf8'))
  const script = compileScript(descriptor, { id: 'file-menu-render-test' })
  const template = compileTemplate({ source: descriptor.template.content, filename, id: 'file-menu-render-test', ssr: true, ssrCssVars: [], compilerOptions: { bindingMetadata: script.bindings } })
  assert.equal(template.errors.length, 0)
  const mocks = { vue, 'vue/server-renderer': require('vue/server-renderer'), '@/utils/fileMenu': { fitMenu } }
  const scriptContext = { exports: {}, require: name => mocks[name] }
  vm.runInNewContext(compile(script.content), scriptContext)
  const renderContext = { exports: {}, require: name => mocks[name] }
  vm.runInNewContext(compile(template.code), renderContext)
  const component = { ...scriptContext.exports.default, ssrRender: renderContext.exports.ssrRender }
  const context = {}
  await renderToString(vue.createSSRApp(component, { x: 0, y: 0, notice: 'Inspecting selected changes', items: [{ id: 'discard', label: 'Discard folder', disabled: true }] }), context)
  assert.match(context.teleports.body, /role="status"[^>]*>Inspecting selected changes/)
  assert.match(context.teleports.body, /disabled/)
  const ready = {}
  await renderToString(vue.createSSRApp(component, { x: 0, y: 0, items: [{ id: 'discard', label: 'Discard folder', disabled: false }] }), ready)
  assert.match(ready.teleports.body, /Discard folder/)
  assert.doesNotMatch(ready.teleports.body, / disabled(?:[ =>])/)
})


test('multi-selection context stages and copies exactly the selected files', async () => {
  const h = harness()
  const selection = { targets: ['Content/A.txt', 'Source/Game.cpp'], count: 2 }
  await h.openFileContextMenu(pointer, h.file, false, selection)
  assert.equal(h.fileContextMenu.file, null)
  assert.equal(h.contextItems.value.find(item => item.id === 'open').disabled, true)
  assert.equal(h.contextItems.value.find(item => item.id === 'history').disabled, true)
  await h.runContextAction('copy-relative')
  assert.deepEqual(h.calls.at(-1), ['copy', 'Content/A.txt\nSource/Game.cpp'])
  await h.openFileContextMenu(pointer, h.file, false, selection)
  await h.runContextAction('stage')
  assert.deepEqual(Array.from(h.calls.at(-1)[1]), ['Content/A.txt', 'Source/Game.cpp'])
  h.stop()
})

test('path filtering preserves staged choices and folder selection clears stale file diff', async () => {
  const h = harness()
  h.staging.paths = ['Source/Game.cpp']
  h.fileQuery.value = 'content/'
  assert.deepEqual(Array.from(h.filteredFiles.value.map(file => file.path)), ['Content/A.txt', 'Content/B.txt'])
  assert.deepEqual(Array.from(h.staging.paths), ['Source/Game.cpp'])
  h.selectedFile.value = 'Content/A.txt'
  h.handleChangeSelection(['Content/A.txt', 'Content/B.txt'], false, false)
  assert.equal(h.selectedFile.value, null)
  assert.equal(h.activePanel.value, false)
  h.stop()
})


test('mixed folder discard opens choices only for conflicts and retains other changes', async () => {
  const h = harness()
  h.workspace.statusList[0].status_code = 'conflicted'
  await h.openFileContextMenu(pointer, h.folder, false)
  assert.ok(h.contextItems.value.find(item => item.id === 'resolve-conflicts'))
  await h.runContextAction('discard')
  assert.equal(h.calls.filter(call => ['preview-discard', 'discard'].includes(call[0])).length, 0)
  assert.deepEqual(Array.from(h.conflictRequest.value.files), ['Content/A.txt'])
  assert.equal(h.conflictRequest.value.otherCount, 1)
  h.stop()
})


test('context stash transfers exactly the selected paths and their workspace and branch', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.folder, false)
  const targets = Array.from(h.fileContextMenu.targets)
  const originWorkspace = h.fileContextMenu.workspace, originBranch = h.fileContextMenu.branch
  await h.runContextAction('stash')
  const route = h.calls.find(call => call[0] === 'route')[1]
  assert.equal(route.name, 'stash')
  assert.deepEqual(Array.from(route.query.files), targets)
  assert.equal(route.query.stashWorkspace, originWorkspace)
  assert.equal(route.query.stashBranch, originBranch)
  assert.equal(targets.includes('Source/Game.cpp'), false)
  h.stop()
})


function svnActions(h) {
  return h.contextItems.value.flatMap(item => item.children || [item])
    .filter(item => item.id.startsWith('svn-file-'))
}

test('SVN menu exposes operations appropriate to each file, directory and selection', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.file, false)
  const ids = () => Array.from(svnActions(h), item => item.id)
  assert.ok(ids().includes('svn-file-move'))
  assert.ok(ids().includes('svn-file-lock'))
  assert.ok(ids().includes('svn-file-unlock'))
  assert.ok(!ids().includes('svn-file-add'))

  h.details.kind = 'dir'
  await h.openFileContextMenu(pointer, h.folder, false)
  assert.ok(ids().includes('svn-file-copy'))
  assert.ok(!ids().includes('svn-file-lock'))
  assert.ok(!ids().includes('svn-file-changelist'))

  h.details.kind = 'file'
  h.details.historyUrl = null
  h.file.entry.status_code = 'unversioned'
  await h.openFileContextMenu(pointer, h.file, false)
  assert.deepEqual(ids(), ['svn-file-add'])
  await h.runContextAction('svn-file-add')
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    ['svn', '/wc', 'file:///repo/dev', { kind: 'add', target: 'Content/A.txt' }],
    ['refresh'],
  ])

  await h.openFileContextMenu(pointer, h.file, false, {
    targets: ['Content/A.txt', 'Source/Game.cpp'], count: 2,
  })
  assert.deepEqual(ids(), [])
  h.file.entry.status_code = 'conflicted'
  await h.openFileContextMenu(pointer, h.file, false)
  assert.deepEqual(ids(), [])
  h.stop()
})

test('read-only context actions show the result in place and allow a stale status snapshot', async () => {
  const h = harness()
  h.workspace.statusIsStale = true
  await h.openFileContextMenu(pointer, h.file, false)
  assert.equal(svnActions(h).find(item => item.id === 'svn-file-move').disabled, true)
  await h.runContextAction('svn-file-move')
  assert.equal(h.fileTool.value, null)
  await h.runContextAction('svn-file-properties')
  assert.equal(h.fileTool.value.output, 'SVN output')
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    ['svn', '/wc', 'file:///repo/dev', { kind: 'properties', target: 'Content/A.txt' }],
  ])
  h.stop()
})

test('the row plus adds only a fresh unversioned path to SVN without staging or opening a dialog', async () => {
  const h = harness()
  h.workspace.rawStatusList = [entry('New Folder', 'unversioned'), entry('Existing.txt')]
  await h.addUnversionedPath('Existing.txt')
  h.workspace.statusIsStale = true
  await h.addUnversionedPath('New Folder')
  assert.deepEqual(h.calls, [])
  h.workspace.statusIsStale = false
  await h.addUnversionedPath('New Folder')
  assert.equal(h.fileTool.value, null)
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    ['svn', '/wc', 'file:///repo/dev', { kind: 'add', target: 'New Folder' }],
    ['refresh'],
  ])
  h.stop()
})

test('rename uses a focused dialog and submits its captured target and branch only after confirmation', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('svn-file-move')
  const request = h.fileTool.value
  assert.equal(request.kind, 'move')
  assert.equal(request.destination, 'Content/A.txt')
  assert.equal(h.canApplyFileTool(request), false)
  assert.deepEqual(h.calls, [])
  request.destination = 'Content/Renamed.txt'
  assert.equal(h.canApplyFileTool(request), true)
  await h.executeFileTool(request)
  assert.equal(h.fileTool.value, null)
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    ['svn', '/wc', 'file:///repo/dev', {
      kind: 'move', target: 'Content/A.txt', destination: 'Content/Renamed.txt',
    }],
    ['refresh'],
  ])
  h.stop()
})

test('a branch change, status refresh or stale status prevents a queued file write', async () => {
  const h = harness()
  for (const invalidate of [
    () => { h.workspace.statusList = [...h.workspace.statusList] },
    () => { h.workspace.statusIsStale = true },
    () => { h.workspace.svnInfo.url = 'file:///repo/another-branch' },
  ]) {
    await h.openFileContextMenu(pointer, h.file, false)
    await h.runContextAction('svn-file-delete')
    const request = h.fileTool.value
    assert.equal(h.canApplyFileTool(request), true)
    invalidate()
    assert.equal(h.canApplyFileTool(request), false)
    await h.executeFileTool(request)
    assert.deepEqual(h.calls, [])
    h.fileTool.value = null
    h.workspace.statusIsStale = false
  }
  h.stop()
})

test('an export picker result cannot target a different working copy after switching', async () => {
  const h = harness({
    save: async () => { h.workspace.currentPath = '/other'; return '/export/A.txt' },
  })
  await h.openFileContextMenu(pointer, h.file, false)
  await h.runContextAction('svn-file-export')
  assert.deepEqual(h.calls, [])
  h.stop()
})


test('refreshing the same repository URL does not close an open file menu', async () => {
  const h = harness()
  await h.openFileContextMenu(pointer, h.file, false)
  h.workspace.svnInfo = { ...h.workspace.svnInfo, revision: 5 }
  h.staging.paths = []
  assert.equal(h.fileContextMenu.visible, true)
  await h.runContextAction('svn-file-info')
  assert.equal(h.fileTool.value.output, 'SVN output')
  h.stop()
})


test('Binaries visibility filters only unstaged project/plugin changes and preserves conflicts and staging', async () => {
  const h = harness()
  const project = entry('Binaries/Win64/app.dll')
  const plugin = entry('Plugins/P\\bINARIES\\editor.modules', 'conflicted')
  const directory = entry('Plugins/Other/Binaries', 'deleted')
  const similar = entry('Source/BinariesOld/a.dll')
  const filename = entry('Content/Binaries.txt')
  const staged = entry('Binaries/Staged.dll')
  h.workspace.statusList = [project, plugin, directory, similar, filename, staged]
  h.staging.eligible = h.workspace.statusList
  h.staging.paths = [staged.path]
  const paths = files => Array.from(files.value, file => file.path)

  assert.equal(h.unstagedTotal.value, 5)
  await h.openFileContextMenu(pointer, h.file, false)
  h.selectedFile.value = project.path
  h.settings.hideUnstagedBinaries = true
  await vue.nextTick()
  assert.equal(h.fileContextMenu.visible, false)
  assert.equal(h.selectedFile.value, null)
  assert.equal(h.hiddenUnstagedBinariesCount.value, 3)
  assert.equal(h.unstagedTotal.value, 2)
  assert.deepEqual(paths(h.unstagedFiles), [similar.path, filename.path])
  assert.deepEqual(paths(h.stagedFiles), [staged.path])
  assert.deepEqual(h.staging.paths, [staged.path])
  assert.equal(h.workspace.statusList.length, 6)

  h.route.name = 'conflicts'
  assert.deepEqual(paths(h.unstagedFiles), [plugin.path])
  h.route.name = 'workspace'

  const displayedFile = tree.buildChangeTree([similar])[0].children[0]
  await h.openFileContextMenu(pointer, displayedFile, false)
  await h.runContextAction('stage-all')
  assert.deepEqual(Array.from(h.calls.find(call => call[0] === 'stage')[1]), [similar.path, filename.path])
  await h.discardTargets(paths(h.filteredFiles))
  const preview = h.calls.find(call => call[0] === 'preview-discard')
  assert.deepEqual(Array.from(preview[2]), [similar.path, filename.path, staged.path])
  assert.deepEqual(Array.from(preview[4]), [project.path, tree.normalizePath(plugin.path), directory.path])
  h.settings.hideUnstagedBinaries = false
  assert.equal(h.unstagedTotal.value, 5)
  h.stop()
})

test('a subworkspace under Binaries hides relative rows, and directories above the SVN root are excluded', () => {
  const flow = vue.reactive({ busy: false, identity: { root: '/fixture/Binaries/project' } })
  const h = harness({ flow })
  h.workspace.currentPath = '/fixture/Binaries/project'
  h.settings.hideUnstagedBinaries = true
  assert.equal(h.unstagedTotal.value, 3)
  h.workspace.currentPath += '/Plugins/P/Binaries/Win64'
  assert.equal(h.unstagedTotal.value, 0)
  h.route.name = 'conflicts'
  assert.equal(h.hiddenUnstagedBinariesCount.value, 0)
  h.stop()
})

test('missing tracked files expose explicit SVN deletion without staging or a dialog', async () => {
  const h = harness()
  h.file.entry.status_code = 'missing'
  h.details.exists = false
  await h.openFileContextMenu(pointer, h.file, false)
  assert.equal(svnActions(h).find(item => item.id === 'svn-file-markDeleted').label, 'workspace.markDeleted')
  assert.equal(svnActions(h).some(item => item.id === 'svn-file-delete'), false)
  assert.deepEqual(h.calls, [])
  await h.runContextAction('svn-file-markDeleted')
  assert.equal(h.fileTool.value, null)
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls)), [
    ['svn', '/wc', 'file:///repo/dev', { kind: 'markDeleted', target: 'Content/A.txt' }],
    ['refresh'],
  ])
  h.stop()
})
