// A server without background jobs, such as a Cloudflare Worker, has no tunnel, backups or timings. Its
// menu, search and Settings leave those pages out, and digital employees unless the server says it runs them.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const vm=require('node:vm');
const {recordDom,section}=require('./record-test-support.cjs');

const serverPages=['Backups','Performance','Connectors','Calendars','Employees','Remote'];

function app(meta,scope='owner'){
 const {document,main,$}=recordDom(),calls=[],names=[];
 const ctx=vm.createContext({document,main,$,uiId:0,language:'en',catalogs:{},cur:'Remote',meta:{entities:{},...meta},
  me:{actor:'admin',scope,roles:[],is_user:true,has_password:false},ROLE:{},signInLink:null,hasAutos:false,side:$('aside'),
  location:{origin:'https://app.example.com',protocol:'https:'},
  can:need=>['use','build','owner'].indexOf(scope)>=['use','build','owner'].indexOf(need),
  installed:()=>true,modernDesign:()=>false,head:()=>'Head',foot:()=>'Footer',workspaceHeader(){},languagePicker:()=>$('select'),
  appearanceCard:()=>$('div'),exportCard:()=>Object.assign($('div'),{textContent:'Export this app'}),employeeModelsHref:'#/Settings/ai-models',
  workspaceNavigation:()=>({item:name=>names.push(name),grp:(key,title,fn)=>fn(ctx.side)}),
  api:async(method,path)=>{calls.push(path);return {limited:true,mode:'off',note:'Ask an admin.'}}});
 vm.runInContext([
  section('function uiText(','function languagePicker('),
  section('const ui={','// Optional records/searchRecords'),
  section('const connectorEntities=','const backgroundJobsUrl='),
  section('function canSeeCalendars()','\n'),
  section('const canSeeEmployees=','\n'),
  section('function pageWorks(','workspaceHeader()}')+'workspaceHeader()}',
  section('async function remotePage()','// calendars-settings-helpers:start'),
  section('function pageAction(',"const us=await api('GET','/users')")+'}',
  section('function connectPage()','// Explain (GET /explain)'),
 ].join('\n'),ctx);
 vm.runInContext('ui',ctx).user=()=>$('span');
 return {ctx,main,names,calls,menu(){names.length=0;vm.runInContext('nav()',ctx);return serverPages.filter(name=>names.includes(name))}};
}
const hosted={background_jobs:false};

test('the menu leaves out what a server without background jobs cannot do',()=>{
 assert.deepEqual(app({}).menu(),serverPages);
 const there=app(hosted);
 assert.deepEqual(there.menu(),[]);
 for(const name of ['Changes','Contract','Assets','Connect','Audit','Settings','Sign out'])assert.ok(there.names.includes(name),name);
 assert.deepEqual(app({...hosted,hosted_backups:true}).menu(),['Backups'],'a host with a bucket for them keeps backups');
 assert.deepEqual(app(hosted,'use').menu(),[]);
 assert.deepEqual(app({},'use').menu(),['Remote']);
});

test('connectors and calendars that the contract uses stay in the menu',()=>{
 assert.deepEqual(app({...hosted,entities:{Mail:{source:{}}}}).menu(),['Connectors']);
 assert.deepEqual(app({...hosted,has_calendar_push:true}).menu(),['Calendars']);
});

test('digital employees are there when the server says it runs them',async()=>{
 const there=app({...hosted,employees:true});
 assert.deepEqual(there.menu(),['Employees']);
 await there.ctx.settingsPage();
 assert.ok(there.main.textContent.includes('Manage AI models'));
});

test('Settings links only to pages that work',async()=>{
 for(const [meta,shown] of [[{},true],[hosted,false]]){
  const {ctx,main}=app(meta);
  await ctx.settingsPage();
  for(const label of ['Manage AI models','Manage backups','Manage connectors','Manage calendars','Export this app'])
   assert.equal(main.textContent.includes(label),shown,label);
 }
});

test('the address of Remote access says the app is online and asks the server nothing',async()=>{
 const there=app(hosted,'use');
 await there.ctx.remotePage();
 assert.match(there.main.textContent,/online at https:\/\/app\.example\.com/);
 assert.doesNotMatch(there.main.textContent,/only this computer/);
 assert.deepEqual(there.calls,[]);
 const here=app({},'use');
 await here.ctx.remotePage();
 assert.match(here.main.textContent,/only this computer/);
 assert.deepEqual(here.calls,['/remote-access']);
});

test('Connect an AI client speaks of the own computer only where the app runs on one',()=>{
 const there=app(hosted);
 there.ctx.connectPage();
 assert.match(there.main.textContent,/https:\/\/app\.example\.com\/mcp/);
 assert.doesNotMatch(there.main.textContent,/null|stdio|deploy-cloudflare/);
 const here=app({});
 here.ctx.location.protocol='http:';
 here.ctx.connectPage();
 assert.match(here.main.textContent,/stdio/);
 assert.match(here.main.textContent,/deploy-cloudflare/);
});
