const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {recordDom,section}=require('./record-test-support.cjs');

const link={title:'Site "<name>&'};
function render(screen,setting){
 const {document,main,$}=recordDom();
 const location={origin:'https://app.example.com',pathname:'/tasks',search:'?mine=1&sort=a%2Bb',hash:'#today',assign(url){this.dest=url}};
 const ctx=vm.createContext({uiId:0,document,main,$,location,URL,side:$('aside'),meta:null,language:'en',catalogs:{},
  screenTiming:{session(){}},languagePicker:()=>$('select'),syncOpenAppBanner(){},
  approved:false,setting,dirty:false});
 vm.runInContext([
  section('function uiText(', 'function languagePicker('),
  section('const ui={','// Optional records/searchRecords'),
  section('function field(fm,','let locked=false,signing='),
  'let locked=false;signInLink=setting;ui.appBanner=()=>{};ui.dialog=opts=>{globalThis.opts=opts;return {pane:{querySelector:()=>$("header")}}};',
  section('let leaving=null;', '// mcp-shared:end'),
  'ui.confirm=async options=>{globalThis.warning=options;return approved};',
  screen==='setup'?'setupAdmin(true)':'signIn()',
 ].join('\n'),ctx);
 return ctx;
}

for(const screen of ['setup','login']){
 test(screen+' starts with the original password form when links are off',()=>{
  const {opts}=render(screen);
  assert.equal(opts.body.querySelector('details'),null);
  assert.ok(opts.body.querySelector('input'));
  assert.equal(opts.actions.at(-1).type,'submit');
  // The language picker comes first on the page, but people start with their name.
  assert.equal(opts.initialFocus.autocomplete,'username');
 });
 test(screen+' leads with an escaped link and a closed password disclosure',async()=>{
  const ctx=render(screen,link);
  const {body,initialFocus}=ctx.opts;
  const details=body.querySelector('details');
  assert.equal(details.querySelector('summary').textContent,'Use a password');
  assert.ok(!details.open);
  assert.ok(details.querySelector('input'));
  assert.ok(details.querySelector('button'));
  if(screen==='setup')assert.match(details.textContent,/Setup code/);
  assert.equal(initialFocus.textContent,'Continue with '+link.title);
  assert.equal(initialFocus.querySelector('name'),null);
  const url=new URL(initialFocus.href);
  assert.equal(url.origin+url.pathname,'https://app.example.com/auth/start');
  assert.equal(url.searchParams.get('next'),'/tasks?mine=1&sort=a%2Bb#today');
  assert.deepEqual([...url.searchParams.keys()],['next']);
  assert.equal(url.hash,'');
  ctx.dirty=true;
  await initialFocus.onclick({preventDefault(){}});
  assert.equal(ctx.location.dest,undefined);
  assert.equal(ctx.warning.title,'Leave without saving?');
  assert.equal(ctx.warning.layer,screen==='setup'?'nested':'signin');
  ctx.approved=true;
  await initialFocus.onclick({preventDefault(){}});
  assert.equal(ctx.location.dest,url.href);
 });
}

test('People shows the plus name and confirms a fresh account before allowing return',async()=>{
 const {document,main,$}=recordDom();
 let items=[],confirm,approved=false;
 const calls=[];
 const ctx=vm.createContext({document,$,when:v=>v,language:'en',catalogs:{},api:async(method,path)=>{
  if(method==='GET')return {items};
  calls.push(path);
 }});
 vm.runInContext([section('function uiText(', 'function languagePicker('),
  section('const ui={','// Optional records/searchRecords'),
  section('async function removedPeople(', 'async function settingsPage(')].join('\n'),ctx);
 vm.runInContext("ui",ctx).confirm=async opts=>{confirm=opts;return approved};
 vm.runInContext("ui",ctx).busy=(_,fn)=>fn();
 await ctx.removedPeople(main,fn=>fn());
 assert.equal(main.children.length,0);
 items=[{name:'lee+work',removed_at:'2026-12-12',id:'a/b'}];
 await ctx.removedPeople(main,fn=>fn());
 assert.match(main.textContent,/lee\+work/);
 const button=main.querySelector('button');
 await button.onclick();
 assert.ok(confirm.title.includes('lee+work')&&confirm.message.includes('everyday access'));
 assert.equal(calls.length,0);
 approved=true;
 await button.onclick();
 assert.deepEqual(calls,['/users/removed/a%2Fb/allow']);
});


test('People displays the literal plus name and removes that exact linked account',async()=>{
 const {document,main,$}=recordDom();
 const calls=[];
 let warning;
 const ctx=vm.createContext({document,$,meta:{roles:{}},me:{actor:'admin'},language:'en',catalogs:{},
  uiId:0,ROLE:{use:'Use'},api:async(method,path)=>calls.push([method,path]),inPeople:fn=>fn(),
  us:{items:[{name:'lee+work',role:'use',linked:true}]},croles:[],roles:[['use','Use']],
  sel:()=>({control:$('select')}),main});
 vm.runInContext([section('function uiText(', 'function languagePicker('),
  section('const ui={','// Optional records/searchRecords'),
  'const peopleRows=[];',
  section('for(const u of us.items){const tr=', 'const r1=ui.el('),
  'main.append(...peopleRows[0]);'].join('\n'),ctx);
 const ui=vm.runInContext('ui',ctx);
 ui.busy=(_,fn)=>fn();
 ui.confirm=async opts=>{warning=opts;return true};
 assert.match(main.textContent,/lee\+work/);
 await main.querySelectorAll('button').find(b=>b.textContent==='Remove').onclick();
 assert.match(warning.message,/until you let them back in/);
 assert.deepEqual(calls,[['DELETE','/users/lee%2Bwork']]);
});

test('Your apps is optional and uses the same unsaved-change check',async()=>{
 const ctx=render('login');
 const options=[];
 Object.assign(ctx,{me:{actor:'admin'},ROLE:{},meta:{},cur:'',installed:()=>true,
  can:()=>false,canSeeConnectors:()=>false,canSeeCalendars:()=>false,canSeeEmployees:()=>false,pageWorks:()=>true,
  modernDesign:()=>false,head:()=>'Head',foot:()=>'Footer',workspaceHeader(){},
  workspaceNavigation:()=>({item:(name,parent,fn)=>options.push({name,fn}),grp:(key,title,fn)=>fn(ctx.side)})});
 vm.runInContext('ui',ctx).user=()=>ctx.$('span');
 vm.runInContext(section('function nav(){const person=', 'workspaceHeader()}')+'workspaceHeader()}',ctx);
 for(const setting of [undefined,link]){
  vm.runInContext('signInLink=setting;nav()',Object.assign(ctx,{setting}));
  assert.ok(!options.some(o=>o.name==='Your apps'));
 }
 ctx.setting={...link,home:'https://example.com/apps?q=%22%3Ctag%3E%22'};
 vm.runInContext('signInLink=setting;nav()',ctx);
 const apps=options.find(o=>o.name==='Your apps');
 ctx.dirty=true;
 await apps.fn();
 assert.equal(ctx.location.dest,undefined);
 ctx.approved=true;
 await apps.fn();
 assert.equal(ctx.location.dest,ctx.setting.home);
});

test('My password explains how to get a first password and keeps the old form for password accounts',async()=>{
 for(const has_password of [true,false]){
  const {document,main,$}=recordDom();
  const ctx=vm.createContext({document,main,$,language:'en',catalogs:{},uiId:0,meta:{},me:{is_user:true,has_password},
   can:()=>false,canSeeConnectors:()=>false,canSeeCalendars:()=>false,pageWorks:()=>true,languagePicker:()=>$('select')});
  vm.runInContext([section('function uiText(', 'function languagePicker('),
   section('const ui={','// Optional records/searchRecords'),
   section('function pageAction(', "const us=await api('GET','/users')")+'}'].join('\n'),ctx);
  await ctx.settingsPage();
  assert.equal(main.querySelectorAll('input').length,has_password?2:0);
  if(!has_password)assert.match(main.textContent,/no password.*admin can set one/i);
 }
});
