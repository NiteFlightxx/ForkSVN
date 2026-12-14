const { test } = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const ts = require('typescript')
const vue = require('vue')
function load(path, mocks = {}, extra = {}) {
  const context = { exports:{}, require:name => { assert.ok(name in mocks,name); return mocks[name] }, ...extra }
  vm.runInNewContext(ts.transpileModule(fs.readFileSync(path,'utf8'),{compilerOptions:{module:ts.ModuleKind.CommonJS,target:ts.ScriptTarget.ES2020}}).outputText,context)
  return context.exports
}
const document = load('src/utils/diffDocument.ts')
const pairs = load('src/utils/diffPairs.ts',{'./diffDocument':document})
const { compareScenes, graphChange, makeScene, pairGraphs, pinKey } = load('src/utils/blueprintCompare.ts')

test('Blueprint graphs pair by object path or a unique saved GUID', () => {
  const graph = (key, name, guid = null) => ({ key, name, guid, class: 'EdGraph', nodes: [] })
  const old = graph('BP:OldName', 'OldName', 'saved-guid')
  const renamed = graph('BP:NewName', 'NewName', 'saved-guid')
  const a = graph('BP:A.EventGraph', 'EventGraph')
  const b = graph('BP:B.EventGraph', 'EventGraph')
  const result = pairGraphs({ base: { graphs: [old, a] }, working: { graphs: [renamed, b] } })
  assert.deepEqual(Array.from(result, pair => [pair.base?.key, pair.working?.key, graphChange(pair)]), [
    ['BP:OldName', 'BP:NewName', 'modified'],
    [undefined, 'BP:B.EventGraph', 'added'],
    ['BP:A.EventGraph', undefined, 'removed'],
  ])
})

test('Blueprint differences preserve wire endpoints and distinguish pin edits from layout changes', () => {
  const pin = (id, output, links, defaultValue = null) => ({
    id, name: id, label: id, output, links, typeLabel: 'int', defaultValue, category: 'int',
  })
  const node = (id, x, pins) => ({ id, title: id, class: 'K2Node', x, y: 0, pins, properties: {} })
  const a = node('A', 0, [pin('Out', true, [{ node: 'B', pin: 'In' }, { node: 'missing', pin: 'In' }])])
  const b = node('B', 140, [pin('In', false, [{ node: 'A', pin: 'Out' }], '1')])
  const base = { nodes: [a, b] }
  const working = { nodes: [{ ...a, x: 10, pins: [pin('Out', true, [])] }, {
    ...b, pins: [pin('In', false, [], '2')],
  }] }
  const left = makeScene(base)
  const right = makeScene(working)
  const result = compareScenes(left, right, true)
  assert.equal(left.wires.length, 1)
  assert.equal(right.wires.length, 0)
  assert.equal(result.marks.working.nodes.get('A'), 'moved')
  assert.equal(result.marks.working.pins.get(pinKey('B', 'In')), 'modified')
  assert.equal(result.changes.find(change => change.kind === 'removed').selection.to, pinKey('B', 'In'))
  assert.equal(compareScenes(left, right, false).changes.length, 0)
})

test('side-by-side pairs retain every deletion and insertion, including unequal blocks and properties',()=>{
  const text='--- old\n+++ new\n@@ -1,3 +1,2 @@\n-a\n-b\n-c\n+x\n+y\nProperty changes on: folder\nModified: svn:ignore\n## -0,0 +1 ##\n+*.tmp'
  const rows=pairs.pairDiffRows(text)
  assert.deepEqual(Array.from(rows.filter(row=>row.left?.className==='diff-removed'),row=>row.left.text),['a','b','c'])
  assert.deepEqual(Array.from(rows.filter(row=>row.right?.className==='diff-added'),row=>row.right.text),['x','y','*.tmp'])
  assert.ok(rows.some(row=>row.left?.text==='c' && row.right===null))
  assert.ok(rows.some(row=>row.left?.text==='Property changes on: folder'))
})
test('snapshot comparison keeps shared prefix and suffix out of the change block',()=>{
  assert.equal(pairs.snapshotDiff('a\nold\nz','a\nnew\nz'),'--- BASE\n+++ Saved\n@@ -2,1 +2,1 @@\n-old\n+new')
  assert.equal(pairs.snapshotDiff('same','same'),'')
})
test('repository view state is isolated and tab reordering or closing never invents targets',()=>{
  const ui=load('src/utils/repositoryUi.ts')
  ui.repositoryUi('/synthetic/a').route='log'
  ui.repositoryUi('/synthetic/a').workspace={filter:'modified',query:'asset',selected:'a.uasset',scroll:[52,26]}
  assert.equal(ui.repositoryUi('/synthetic/b').route,'workspace')
  assert.equal(ui.repositoryUi('/synthetic/a').workspace.scroll[0],52)
  assert.deepEqual(Array.from(ui.reorderTabs(['a','b','c'],'a','c')),['b','c','a'])
  assert.deepEqual(Array.from(ui.tabsToClose(['a','b','c'],'b','right')),['c'])
  assert.deepEqual(Array.from(ui.tabsToClose(['a','b','c'],'b','others')),['a','c'])
  assert.deepEqual(Array.from(ui.tabsToClose(['a','b'],'unknown','others')),[])
})
function commitHarness(options={}) {
  const entry=(path,status_code='modified')=>({path,status_code,prop_status:'none'})
  const workspace=vue.reactive({currentPath:'/synthetic/a',svnInfo:{url:'file:///synthetic/dev'},statusList:[entry('a.txt')],rawStatusList:options.entries||[entry('a.txt')],statusIsStale:false})
  const staging=vue.reactive({key:'a:dev',paths:workspace.rawStatusList.map(entry=>entry.path),ready:true,stage(paths){this.paths=[...paths]},unstage(paths,key){calls.push(['unstage',key,...paths]);this.paths=this.paths.filter(path=>!paths.includes(path))}})
  const draft=vue.reactive({key:'draft-a',message:'Summary\n\nDetails',clearIfUnchanged(key,message){if(this.key===key&&this.message===message)this.message=''}})
  const calls=[], storage=new Map()
  const flow=vue.reactive({busy:false,async perform(_title,operation){if(this.busy)throw new Error('busy');this.busy=true;try{return await operation()}finally{this.busy=false}}})
  const api={svnStatus:async()=>{throw new Error('Full workspace status must not be queried by commit UI')},svnAdd:async(_path,files)=>{calls.push(['add',...files]); workspace.rawStatusList=workspace.rawStatusList.map(entry=>({...entry,status_code:'added'}));return{success:true}},svnCommit:async(...args)=>{calls.push(['commit',...args]);if(options.commit)return options.commit(...args); const added=workspace.rawStatusList.some(e=>e.status_code==='unversioned'); if(added){calls.push(['add',...args[2]]); workspace.rawStatusList=workspace.rawStatusList.map(e=>({...e,status_code:'added'}))} return {success:true,output:'Committed',error:null,added}}}
  const mocks={vue,'vue-i18n':{useI18n:()=>({t:key=>key})},'element-plus':{ElMessage:{success:message=>calls.push(['success',message]),warning:message=>calls.push(['warning',message])}},'@/stores/workspace':{useWorkspaceStore:()=>workspace},'@/stores/workflows':{useWorkflowStore:()=>flow},'@/stores/staging':{useStagingStore:()=>staging},'@/stores/commitDraft':{useCommitDraftStore:()=>draft},'@/composables/useWorkspace':{useWorkspace:()=>({applyCommitResult:async()=>true})},'@/composables/useSettings':{useSettings:()=>({settings:{}})},'@/api/svn':api}
  const {useStagedCommit}=load('src/composables/useStagedCommit.ts',mocks,{
    localStorage:{getItem:key=>storage.get(key),setItem:(key,value)=>storage.set(key,value)},
  })
  const scope=vue.effectScope()
  return {...scope.run(useStagedCommit),workspace,staging,draft,flow,calls,api}
}
test('submission failure keeps selection and the complete message available for retry',async()=>{
  const h=commitHarness({commit:async()=>{throw new Error('offline')}})
  let presented = false
  await h.submit(async () => { presented = true })
  assert.equal(presented, false)
  assert.match(h.error.value,/offline/)
  assert.equal(h.draft.message,'Summary\n\nDetails')
  assert.deepEqual(Array.from(h.staging.paths),['a.txt'])
  assert.equal(h.flow.busy,false)
})
test('new files are added and re-reviewed before a separate explicit submission',async()=>{
  const h=commitHarness({entries:[{path:'new.txt',status_code:'unversioned',prop_status:'none'}]})
  assert.equal(h.needsAdd.value,true)
  let presented = false
  await h.submit(async () => { presented = true })
  assert.equal(presented, false)
  assert.equal(h.calls.filter(call=>call[0]==='add').length,1)
  assert.equal(h.calls.filter(call=>call[0]==='commit').length,1)
  assert.equal(h.draft.message,'Summary\n\nDetails')
  assert.equal(h.notice.value,'commit.reviewAdded')
  assert.equal(h.needsAdd.value,false)
  await h.submit()
  assert.equal(h.calls.filter(call=>call[0]==='commit').length,2)
  assert.equal(h.draft.message,'')
  assert.deepEqual(Array.from(h.staging.paths),[])
})
test('a completed commit presents success once after updating the staged paths and draft', async () => {
  const h = commitHarness()
  let stateAtPresentation
  await h.submit(async announce => {
    stateAtPresentation = { staged: [...h.staging.paths], message: h.draft.message }
    announce()
    announce()
  })
  assert.deepEqual(stateAtPresentation, { staged: [], message: '' })
  assert.deepEqual(h.calls.filter(([type]) => type === 'success'), [['success', 'experience.commitSuccess']])
})

test('a presentation failure keeps the normal success notification', async () => {
  const h = commitHarness()
  await h.submit(async () => { throw new Error('Animation unavailable') })
  await new Promise(resolve => setImmediate(resolve))
  assert.equal(h.error.value, '')
  assert.deepEqual(h.calls.filter(([type]) => type === 'success'), [['success', 'experience.commitSuccess']])
})

test('direct submission requires fresh staged paths and a nonblank message',async()=>{
  const h=commitHarness()
  h.staging.ready=false
  await h.submit()
  assert.equal(h.canSubmit.value,false)
  h.staging.ready=true
  h.draft.message='  '
  await h.submit()
  assert.equal(h.canSubmit.value,false)
  h.draft.message='Valid summary'
  h.staging.paths=[]
  await h.submit()
  assert.equal(h.canSubmit.value,false)
  assert.equal(h.calls.length,0)
})
test('backend scope validation failure preserves the draft without a full workspace scan',async()=>{
  const h=commitHarness({commit:async()=>{throw new Error('Selected path is no longer changed')}})
  await h.submit()
  assert.ok(h.error.value);assert.ok(h.draft.message)
  assert.deepEqual(Array.from(h.staging.paths),['a.txt'])
})

test('duplicate clicks cannot submit twice and edits made while submitting keep the new draft',async()=>{
  let finish
  const h=commitHarness({commit:()=>new Promise(resolve=>{finish=resolve})})
  const pending=h.submit();await new Promise(resolve=>setImmediate(resolve));await h.submit()
  h.draft.message='Next change';finish({success:true,output:'Committed'});await pending
  assert.equal(h.calls.filter(call=>call[0]==='commit').length,1);assert.equal(h.draft.message,'Next change')
})
test('hidden staged paths stay in the reviewed submission instead of silently dropping out',async()=>{
  const h=commitHarness({entries:[{path:'a.txt',status_code:'modified',prop_status:'none'},{path:'hidden.txt',status_code:'modified',prop_status:'none'}]})
  await h.submit();assert.deepEqual(Array.from(h.calls.find(call=>call[0]==='commit')[3]),['a.txt','hidden.txt'])
})
test('all five locales provide the same new workflow controls',()=>{
  const {experienceLocales}=load('src/i18n/experience.ts')
  const keys=Object.keys(experienceLocales['en-US']).sort()
  assert.equal(Object.keys(experienceLocales).length,5)
  for(const messages of Object.values(experienceLocales))assert.deepEqual(Object.keys(messages).sort(),keys)
})


test('added directory review expands only actual backend-added roots', async () => {
  const h = commitHarness({ entries: [
    {path:'new',status_code:'unversioned',prop_status:'none'},
    {path:'existing',status_code:'normal',prop_status:'modified'},
  ] })
  h.api.svnCommit = async () => {
    h.workspace.rawStatusList = [
      {path:'new',status_code:'added',prop_status:'none'},
      {path:'new/a.txt',status_code:'added',prop_status:'none'},
      {path:'existing',status_code:'normal',prop_status:'modified'},
      {path:'existing/unselected.txt',status_code:'modified',prop_status:'none'},
    ]
    return {success:true,added:true,addedPaths:['new'],output:''}
  }
  await h.submit()
  assert.deepEqual(Array.from(h.staging.paths), ['new','new/a.txt','existing'])
  assert.ok(h.draft.message)
})

test('all five locales provide the same commit phases and refresh result message', () => {
  const {commitFlowLocales} = load('src/i18n/commitFlow.ts')
  const keys=Object.keys(commitFlowLocales['en-US']).sort()
  assert.equal(Object.keys(commitFlowLocales).length,5)
  for(const messages of Object.values(commitFlowLocales))assert.deepEqual(Object.keys(messages).sort(),keys)
})

test('commit rejection extracts the stale path once and ignores files listed only in progress', () => {
  const workspacePath = load('src/utils/workspacePath.ts')
  const { describeCommitFailure } = load('src/utils/commitFailure.ts', { './workspacePath': workspacePath })
  const workspace = 'D:\\Temp\\Synthetic SVN'
  const path = 'Content/Animation/NAT_O\'Brien.uasset'
  const absolute = workspace + '\\' + path.replaceAll('/', '\\')
  const output = [
    'Sending Content\\Other.uasset',
    'Transmitting file data ..',
    'svn: E155011: Commit failed (details follow):',
    `svn: E155011: File '${absolute}' is out of date`,
    `svn: E170004: While preparing '${absolute}' for commit`,
    `svn: E170004: File '/dev/${path}' is out of date`,
  ].join('\r\n')
  const result = describeCommitFailure(output, workspace)
  assert.equal(result.outOfDate, true)
  assert.deepEqual(Array.from(result.paths), [path])
  const translated = describeCommitFailure(`svn: E160028: „${absolute}”`, workspace)
  assert.equal(translated.outOfDate, true)
  assert.deepEqual(Array.from(translated.paths), [path])
  const other = describeCommitFailure('svn: E165001: Hook rejected a value called E155011', workspace)
  assert.equal(other.outOfDate, false)
  assert.equal(other.paths.length, 0)
})

test('commit progress distinguishes checking, submission, and the final local merge', () => {
  const h = commitHarness()
  assert.equal(h.commitPhase.value, 'checking')
  h.flow.progress = { phase: 'committing' }
  assert.equal(h.commitPhase.value, 'committing')
  h.flow.progress = { phase: 'refreshing' }
  assert.equal(h.commitPhase.value, 'refreshing')
  h.flow.phase = 'refreshing'
  h.flow.progress = { phase: 'committing' }
  assert.equal(h.commitPhase.value, 'refreshing')
})


test('an add result from the previous workspace cannot stage paths in the newly opened workspace', async () => {
  let complete
  const h = commitHarness({commit: () => new Promise(resolve => {complete = resolve})})
  const pending = h.submit()
  h.workspace.currentPath = '/synthetic/b'
  h.staging.key = 'b:dev'
  h.staging.paths = ['keep.txt']
  complete({success:true,added:true,addedPaths:['a.txt'],output:''})
  await pending
  assert.deepEqual(Array.from(h.staging.paths), ['keep.txt'])
  assert.ok(h.draft.message)
})

test('an old workspace failure cannot replace feedback in the newly opened workspace', async () => {
  let reject
  const h = commitHarness({commit: () => new Promise((_, fail) => { reject = fail })})
  const pending = h.submit()
  h.workspace.currentPath = '/synthetic/b'
  h.staging.key = 'b:dev'
  reject(new Error('Failure on previous working copy'))
  await pending
  assert.equal(h.error.value, '')
})
