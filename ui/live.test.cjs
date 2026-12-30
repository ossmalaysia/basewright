// Run with node --test ui/live.test.cjs.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {section, recordSource, recordDom} = require('./record-test-support.cjs');
const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// live-helpers:start\n')[1].split('\n// live-helpers:end')[0];

const flush = () => new Promise(resolve => setImmediate(resolve));
function harness(globals={}){
  let now = 0, id = 0;
  const timers = new Map();
  const ctx = vm.createContext({
    uiText:(key,name)=>name===undefined?key:key.replace('{name}',()=>name),
    AbortController,
    File,
    ResizeObserver: class { observe() {} disconnect() {} },
    Date: {now: () => now},
    Math: Object.assign(Object.create(Math), {random: () => .5}),
    setTimeout(fn, delay){timers.set(++id, {at: now+delay, fn}); return id},
    clearTimeout(timer){timers.delete(timer)},
    ...globals,
  });
  vm.runInContext(source, ctx);
  vm.runInContext('Object.assign(globalThis,{liveDelay,livePollDelay})', ctx);
  return {
    ...ctx,
    run: code => vm.runInContext(code,ctx),
    async advance(ms){
      const until = now+ms;
      for(;;){
        const next = [...timers].sort((a,b) => a[1].at-b[1].at)[0];
        if(!next || next[1].at > until) break;
        const [id, timer] = next;
        timers.delete(id);
        now = timer.at;
        timer.fn();
        await flush();
      }
      now = until;
    },
  };
}

function transport(h){
  const streams = [], channels = new Set(), locks = new Map();
  class Source {
    constructor(url){this.url=url;this.events={};streams.push(this)}
    addEventListener(name, fn){this.events[name]=fn}
    emit(name, answer){this.events[name]({data:JSON.stringify(answer)})}
    close(){this.closed=true}
  }
  function channel(){
    const c={
      postMessage(data){
        for(const other of channels)if(other!==c)queueMicrotask(()=>other.onmessage({data}));
      },
      close(){channels.delete(c)},
    };
    channels.add(c);
    return c;
  }
  const webLocks={
    request(name, {signal}, fn){
      const previous=locks.get(name)||Promise.resolve();
      const task=previous.then(()=>{if(!signal.aborted)return fn()});
      locks.set(name,task);
      return task;
    },
  };
  function client(options={}){
    let revoked=0;
    const checks=[], answers=[], responses=[];
    const conn=h.liveConnection({
      person:'Alex',locks:webLocks,channel,Source,idle:()=>0,
      async get(query){
        checks.push(query);
        const response=responses.shift();
        if(response instanceof Error)throw response;
        return response||delta('one');
      },
      answer:(w,prev)=>answers.push([w,prev]),
      signedOut:()=>revoked++,
      ...options,
    });
    return {conn,checks,answers,responses,revoked:()=>revoked};
  }
  return {client,streams};
}
const delta=(cursor,props={})=>({cursor,reset:false,types:[],unread:0,contract_version:1,build:'screen',...props});

function appHarness(record={id:'mail-1',stage:'SENDING',version:1},jitter=()=>0){
  const {$,main,document}=recordDom();
  const banners=new Map(),overlays=[],reads=[],reopens=[];
  let workerUpdates=0,heldRead;
  record={subject:'Status update',...record};
  Object.assign(main,{scrollLeft:0,scrollTop:0});
  const replaceChildren=main.replaceChildren.bind(main);
  main.replaceChildren=(...nodes)=>{replaceChildren(...nodes);main.scrollTop=0};
  Object.assign(document,{hidden:false,getElementById:id=>banners.get(id)?.el,addEventListener(){}});
  const paintBanner=(id,opts)=>{
    if(!opts)banners.delete(id);
    else banners.set(id,{...opts,el:{querySelector:()=>({textContent:opts.text}),closest:()=>null}});
  };
  const h=harness({
    jitter,document,main,overlays,window:{scrollX:0,scrollY:0,getSelection:()=>''},location:{hash:'#/Mail/mail-1'},
    navigator:{serviceWorker:{async getRegistration(){return {async update(){workerUpdates++}}}}},
    meta:{entities:{Mail:{sends:true,send:{on:'approve'},fields:{subject:{type:'text',title:'Subject'}},
      lifecycle:{field:'stage',transitions:[{name:'approve',to:'SENDING'}]}}}},
    me:{contract_version:1},BUILD:'screen',cur:'Mail',lastHash:'#/Mail/mail-1',
    $,ttl:{},labs:{},listState:{},etitle:n=>n,ftitle:(_,k)=>k,fmt:(_,v)=>String(v),can:()=>false,jobTime:t=>t,
    ICONS:{},NEG:/^delete/i,isPhone:()=>false,paintBanner,
    emailCard:()=>({card:$('section'),load(){}}),templateSources:()=>new Set(),relatedCards:()=>null,listSequence:{invalidate(){}},
    async api(){return {...record}},
    async quietGet(url){reads.push(url);await heldRead;return {...record}},
    trackReopen:(...args)=>reopens.push(args),
    paintCount(){},seedInbox(){},liveDay(){},updateBanner:()=>({text:'Update available'}),
    inboxRefresh:{request(){},wake(){}},
  });
  h.run([
    'let screen, ftimer, dayTimer, unread=0, locked=false, liveSignedOut=false, dirty=false, uiId=0;',
    'const live={pause(){},resume(){}}; const liveVisible=()=>!document.hidden;',
    'function setInterval(fn,ms){const tick=()=>{fn();setTimeout(tick,ms+jitter())};setTimeout(tick,ms+jitter())}',
    section('function recordPath(', 'function crumbs('),
    section('function queuedEmailNotice(', 'function sameFormValue('),
    recordSource,
    'ui.appBanner=paintBanner;',
    section('let lastJobsRead=', 'function backgroundJobsCard('),
    'let jobsFetch; function paintJobs(){}',
    section('function poll(){', "document.getElementById('bell').onclick"),
    section('function liveScreen(', 'function liveInteraction('),
    section('function keepView(', 'function liveDay('),
    section('let lastWorkerCheck=', 'async function startLive('),
    section('function liveVisibility(', 'for(const type of'),
    `const loadRecord=openRecord;
     openRecord=(...args)=>{trackReopen(...args);return loadRecord(...args)};`,
  ].join('\n'));
  return {...h,main,banners,overlays,reads,reopens,document,workerUpdates:()=>workerUpdates,
    open:()=>h.run("loadRecord('Mail','mail-1',true)"),setRecord:next=>{record={...record,...next}},
    holdRead(){let release;heldRead=new Promise(resolve=>{release=resolve});return release},
    hint:(types,props={})=>h.run(`liveAnswer(${JSON.stringify(delta('two',{types,...props}))},${JSON.stringify(delta('one'))})`),
  };
}

function listPageHarness(page,language='en',transitions=[]){
  const document={};
  function el(tag,cls,content=[],attrs={}){
    const node={
      tagName:tag.toUpperCase(),dataset:{},children:[],parent:null,
      get textContent(){return this.children.map(c=>typeof c==='string'?c:c.textContent).join('')},
      get isConnected(){return this===document.body||!!this.parent?.isConnected},
      getAttribute:key=>attrs[key]??null,
      matches(selector){return selector.split(',').some(s=>{
        if(s==='[data-focus-item]')return 'focusItem' in this.dataset;
        if(s==='a[href]')return tag==='a'&&this.getAttribute('href')!==null;
        if(s==='[tabindex]')return this.getAttribute('tabindex')!==null;
        return s===tag;
      })},
      closest(selector){return this.matches(selector)?this:this.parent?.closest(selector)},
      querySelectorAll(selector){return this.children.flatMap(c=>typeof c==='string'?[]:[
        ...(c.matches(selector)?[c]:[]),...c.querySelectorAll(selector),
      ])},
      contains(other){return this===other||!!other?.parent&&this.contains(other.parent)},
      focus(){document.activeElement=this},
      addEventListener(){},
      append(...children){for(const c of children.flat(Infinity))if(c!=null){
        if(typeof c!=='string')c.parent=this;
        this.children.push(c);
      }},
      prepend(...children){const old=this.children.splice(0);this.append(...children,...old)},
      replaceChildren(...children){
        if(this.contains(document.activeElement)&&this!==document.activeElement)document.body.focus();
        for(const c of this.children)if(typeof c!=='string')c.parent=null;
        this.children=[];this.append(...children);
      },
    };
    node.append(content);return node;
  }
  const main=el('main'),dialogs=[],seen={record:{},shown:[],errors:[]};
  document.body=el('body','',main);document.body.focus();document.getElementById=()=>null;
  let items=[],refresh;
  const notices=url=>({items:url.includes('&read=1')?items:[],unread:0,read:items.length,more:false});
  const approvals=()=>({count:items.length,items});
  const button=({label,onClick})=>Object.assign(el('button','',label),{click:onClick});
  const h=harness({
    document,main,window:{scrollX:0,scrollY:0},$:tag=>el(tag),
    screen:{active:()=>true},language,meta:{entities:{Deal:{fields:{reason:{}},lifecycle:{transitions}}}},labs:{},
    NEG:/reject/i,etitle:n=>n,humanEnum:s=>s,ago:()=>'',when:()=>'',
    liveVisible:()=>true,liveInteraction:()=>false,livePageReady:(p,fn)=>{refresh=fn},
    approvals,recordPath:(e,id)=>'/records/'+e+'/'+id,sameFormValue:Object.is,readValue:(f,i)=>i.value,
    api:async(method,url)=>{if(url.startsWith('/records/')){if(!seen.record)throw new Error('offline');return seen.record}assert.equal(method,'GET');return page==='Approvals'?approvals():notices(url)},
    quietGet:async url=>notices(url),paintCount(){},pushBox:async()=>el('div'),
    fieldInput:(k,f,v)=>{seen.shown.push(v);return{i:el('input')}},
    ui:{el,button,iconButton:({label,onClick})=>Object.assign(button({label:'',onClick}),{
      getAttribute:key=>key==='aria-label'?label:null,
    }),link:({href,label})=>el('a','',label,{href}),counter:()=>null,chip:()=>null,toneFor:()=>null,
      formError:()=>({clear(){},set:e=>seen.errors.push(e)}),pageHeader:({actions})=>el('header','',actions),
      card:({title,body,footer})=>el('section','',[title,body,footer]),empty:()=>el('div'),
      field:({control})=>({el:control}),dialog:opts=>{dialogs.push(opts);return {result:Promise.resolve(null)}},
    },
  });
  h.run([
    'let unread=0; const inbox={can:true}; function setInbox(){}; const inboxRefresh={wake(){}};',
    'let approvalDeciding=false,approvalReading=0;',
    section('function keepView(', 'function livePageReady('),
    section('function askInputs(', '// The lines of a header'),
    section('async function approvalsPage(', '// Search and go to'),
    section('const swipeAt=', '// The Files page'),
  ].join('\n'));
  return Object.assign(seen,{document,dialogs,
    buttons:label=>main.querySelectorAll('button').filter(b=>(b.getAttribute('aria-label')||b.textContent)===label),
    async open(rows){items=rows;if(page==='Approvals')await h.run('approvalsPage()');
      else{await h.run('notificationsPage()');await this.buttons('Show earlier')[0].click()}},
    async redraw(rows){items=rows;if(page==='Approvals')await h.run('approvalsPage(true,approvals())');else await refresh()},
  });
}

const deal=(id,inputs=[])=>({id,entity:'Deal',label:'Deal '+id,decisions:[{title:'Approve',inputs}]});
const notice=id=>({id,ids:[id,id+'-older'],title:'Same alert',url:'#/Deal/shared',read_at:1});
for(const [page,label,makeItem] of [
  ['Approvals','Approve',deal],
  ['Notifications','Clear Same alert',notice],
]){
  test(page+' drops focus when the focused item is removed',async()=>{
    const a=makeItem('A'),b=makeItem('B');
    for(const rows of [[a,b],[a]]){
      const h=listPageHarness(page);
      await h.open(rows);
      h.buttons(label)[0].focus();
      await h.redraw([b]);
      assert.notEqual(h.document.activeElement,h.buttons(label)[0]);
    }
  });

  test(page+' restores focus to the same item after it moves',async()=>{
    const h=listPageHarness(page),a=makeItem('A'),b=makeItem('B');
    await h.open([a,b]);
    h.buttons(label)[0].focus();
    const moved=a.ids?{...a,ids:[...a.ids].reverse()}:a;
    await h.redraw([b,moved]);
    assert.equal(h.document.activeElement,h.buttons(label)[1]);
  });

  test(page+' drops focus when the control is ambiguous before or after redraw',async()=>{
    const a=makeItem('A'),b=makeItem('B');
    for(const [before,after] of [[[a,a,b],[a,b]],[[a,b],[a,a,b]]]){
      const h=listPageHarness(page);
      await h.open(before);
      h.buttons(label)[0].focus();
      await h.redraw(after);
      assert.equal(h.document.activeElement,h.document.body);
    }
  });
}

test('an approval input dialog names the record',async()=>{
  const h=listPageHarness('Approvals');
  await h.open([deal('A',[{field:'reason'}])]);
  await h.buttons('Approve…')[0].click();
  assert.equal(h.dialogs[0].title,'Approve: Deal A');
});

test('an approval shows what its fields hold, and stops when they could not be read',async()=>{
  const h=listPageHarness('Approvals');
  h.record={id:'A',reason:'Checked with Ana'};
  await h.open([deal('A',[{field:'reason'}])]);
  await h.buttons('Approve…')[0].click();
  assert.deepEqual(h.shown,['Checked with Ana']);
  h.record=null;
  await h.buttons('Approve…')[0].click();
  assert.equal(h.dialogs.length,1);
  assert.deepEqual(h.errors,['offline']);
});

test('an approval shows one note for all decisions with unreadable rules',async()=>{
  const h=listPageHarness('Approvals');
  const item=deal('A');
  item.decisions.push(...['Reject','Return'].map(title=>({title,inputs:[],guard_hidden:true})));
  await h.open([item,deal('B')]);
  assert.equal(h.document.body.textContent.split("This approval has a rule that uses details you can't see. It is checked when you decide.").length,2);
});

test('the localized decision keeps the original record label and transition ID',async()=>{
  const h=listPageHarness('Approvals','zh-CN',[{name:'approve',to:'Accepted',title:'批准'}]);
  const item=deal('Save',[{field:'reason'}]);
  Object.assign(item.decisions[0],{name:'approve',to:'Accepted'});
  await h.open([item]);
  await h.buttons('批准…')[0].click();
  assert.equal(h.dialogs[0].title,'批准: Deal Save');
  assert.equal(item.decisions[0].title,'Approve');
  assert.equal(item.decisions[0].to,'Accepted');
});

test('the minute check reopens a queued email in place when its stage changes',async()=>{
  const h=appHarness();
  h.run('meta.background_jobs=false;livePollSeconds=15');
  await h.open();
  h.main.scrollTop=120;
  h.setRecord({stage:'SENT'});
  await h.advance(59999);assert.equal(h.reads.length,0);
  await h.advance(1);
  assert.deepEqual(h.reopens,[['Mail','mail-1',true]]);
  assert.equal(h.main.scrollTop,120);
  assert.equal(h.banners.has('record-update'),false);
  h.hint(['Mail']);await flush();
  assert.equal(h.reopens.length,1);
});

test('a matching live hint refreshes a sending record within a second of the last check',async()=>{
  const h=appHarness({id:'mail-1',stage:'APPROVED',version:1,$sending:{stalled_since:1,queued_at:0}});
  await h.open();
  h.run('poll()');await flush();
  h.setRecord({stage:'SENT',$sending:undefined});
  h.hint(['Unrelated']);await flush();
  assert.equal(h.reads.length,1);
  h.hint(['Mail']);
  const release=h.holdRead();
  await h.advance(999);assert.equal(h.reads.length,1);
  await h.advance(1);assert.equal(h.reads.length,2);
  h.run('poll()');
  release();await flush();await h.advance(2000);
  assert.deepEqual(h.reopens,[['Mail','mail-1',true]]);
  assert.equal(h.reads.length,2);
  assert.equal(h.banners.has('record-update'),false);
});

test('editing, dirty forms, open dialogs and other record changes still offer Load latest',async()=>{
  for(const [setup,initial,stage] of [
    ['editing','SENDING','SENT'],
    ['dirty=true','SENDING','SENT'],
    ['overlays.push({})','SENDING','SENT'],
    ['screen.line={active:()=>true,blocked:()=>false,read:()=>{}}','SENDING','SENT'],
    ['','SENDING','SENDING'],
    ['','DRAFT','SENDING'],
  ]){
    const h=appHarness({id:'mail-1',stage:initial,version:1});
    await h.open();
    let editor;
    if(setup==='editing'){
      h.main.querySelector('.property-edit').click();
      editor=h.main.querySelector('#f_subject');
      assert.ok(editor?.closest('.inline-editor'));
      assert.equal(h.document.activeElement,editor);
      assert.equal(h.run('dirty'),false);
    }else await h.run(setup);
    h.setRecord({stage,version:2});
    h.hint(['Mail']);await flush();
    assert.deepEqual(h.reopens,[],setup||initial);
    assert.equal(h.banners.get('record-update')?.action?.textContent,'Load latest',setup||initial);
    if(editor)assert.equal(h.main.querySelector('#f_subject'),editor);
  }
});

test('session sign-in clears and suppresses the live sign-in banner until updates resume',async()=>{
  for(const bannerFirst of [false,true]){
    const banners=new Set(),node=()=>({children:[],value:'Alex',append(){},remove(){},replaceChildren(){},prepend(){}});
    let dialog,requests=0,stops=0,resumes=0;
    const h=harness({
      A:'/api/v1',meta:{},me:{actor:'Alex'},offlineBanner:{},$:node,
      languagePicker:node,language:'en',
      document:{getElementById:id=>banners.has(id)},window:{launchQueue:{}},navigator:{userAgent:''},
      location:{href:'https://example.test/#/Mail/mail-1'},ls:{get:()=>'1'},
      matchMedia:()=>({matches:false}),sessionStorage:{getItem:()=>null},
      fetch:async()=>++requests===1?{status:401}:{ok:true,json:async()=>'saved'},
      post:async()=>({name:'Alex'}),live:{stop(){stops++}},liveVisibility(){resumes++},
      screenTiming:{start(){},end(){},session(){}},
      ui:{el:node,input:node,field:()=>({el:node()}),toolbar:node,button:node,card:node,busy:(button,fn)=>fn(),
        appBanner(id,opts){if(opts)banners.add(id);else banners.delete(id)},
        dialog(opts){dialog=opts;return {close(){dialog=null},pane:{querySelector:node}}},
      },
    });
    h.run([
      'let locked=false, signing=null, liveSignedOut=false, installEvt=null;',
      section('const appDisplay=', '// The build this page was served with'),
      section('function field(fm,', 'function setupAdmin('),
      section('async function api(', 'const main=document'),
      section('function showLiveSignIn(', 'async function quietGet('),
    ].join('\n'));
    h.run('syncOpenAppBanner()');
    assert.equal(banners.has('open-app-bar'),true);
    if(bannerFirst){h.run('showLiveSignIn()');assert.equal(banners.has('live-signin'),true)}
    const request=h.run("api('PATCH','/records/Mail/mail-1',{})");
    await flush();
    assert.equal(stops,1);
    assert.equal(dialog.layer,'signin');
    assert.equal(banners.has('live-signin'),false);
    assert.equal(banners.has('open-app-bar'),false);
    h.run('showLiveSignIn()');
    assert.equal(banners.has('live-signin'),false);
    await dialog.form.onsubmit({preventDefault(){}});
    assert.equal(await request,'saved');
    assert.equal(dialog,null);
    assert.equal(h.run('locked || liveSignedOut'),false);
    assert.equal(resumes,1);
    assert.equal(banners.has('live-signin'),false);
    assert.equal(banners.has('open-app-bar'),true);
  }
});

test('the service worker checks once per newer build and throttles visible resumes',async()=>{
  const h=appHarness();
  h.hint([],{contract_version:2});await flush();
  assert.equal(h.workerUpdates(),0);
  h.document.hidden=true;
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),0);
  h.document.hidden=false;
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),1);
  h.hint([],{build:'next'});h.hint([],{build:'next'});await flush();
  assert.equal(h.workerUpdates(),2);
  h.hint([],{build:'later'});h.hint([],{build:'next'});await flush();
  assert.equal(h.workerUpdates(),3);
  await h.advance(179999);
  h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),3);
  await h.advance(1);
  h.run('liveVisibility()');h.run('liveVisibility()');await flush();
  assert.equal(h.workerUpdates(),4);
});

test('page types include both link directions, parts, timelines, rollups and lookup sources',()=>{
  const {liveTypes}=harness();
  const entities={
    Invoice:{fields:{buyer:{type:'ref',entity:'Company'}},parts:[{entity:'Line'}],
      related:{activity:{timeline:[{entity:'Note'},{entity:'Call'}]}},
      computed:{paid:{rollup:{entity:'Payment'}},rate:{expr:"first('Rate', 'code', currency).value"}}},
    Line:{fields:{item:{type:'ref',entity:'Product'}}},Refund:{fields:{invoice:{type:'ref',entity:'Invoice'}}},
    Company:{},Note:{},Call:{},Payment:{},Rate:{},Product:{},Unrelated:{},
  };
  assert.deepEqual([...liveTypes(entities,['Invoice'])].sort(),
    ['Call','Company','Invoice','Line','Note','Payment','Product','Rate','Refund']);
  assert.deepEqual([...liveTypes(entities,['Unrelated','Product'])].sort(),['Line','Product','Unrelated']);
});

test('refreshes wait for interaction, run one at a time and keep one trailing refresh',async()=>{
  const h=harness(),starts=[];
  let release, ready=true;
  const queue=h.liveQueue(()=>{starts.push(true);return new Promise(resolve=>{release=resolve})},()=>3000,()=>ready);
  queue.request();queue.request();await flush();
  assert.equal(starts.length,1);
  await h.advance(3500);
  assert.equal(starts.length,1);
  ready=false;release();await flush();await h.advance(1000);
  assert.equal(starts.length,1);
  ready=true;queue.wake();await h.advance(250);
  assert.equal(starts.length,2);
  queue.request();release();await flush();await h.advance(2999);
  assert.equal(starts.length,2);
  await h.advance(1);
  assert.equal(starts.length,3);
});

test('a late result loses its sequence when the search or page changes',()=>{
  const h=harness();
  let active=true;
  const seq=h.liveSequence(()=>active);
  const search=seq.start();
  seq.invalidate();
  assert.equal(search(),false);
  const quiet=seq.start(), more=seq.start();
  assert.equal(quiet(),false);
  assert.equal(more(),true);
  active=false;
  assert.equal(more(),false);
});

test('visible tabs share the person’s stream and release it on hide or sign-out',async()=>{
  const {client,streams}=transport(harness());
  const a=client(),b=client(),c=client({person:'Sam'});
  for(const tab of [a,b,c])await tab.conn.resume();
  await flush();
  assert.equal(streams.length,2);
  b.conn.checkNow();await flush();
  assert.deepEqual(a.checks,['','?since=one']);
  streams[0].onopen();
  streams[0].emit('live',delta('two',{types:['Invoice']}));
  await flush();
  assert.equal(b.answers.at(-1)[0].cursor,'two');
  assert.equal(c.answers.at(-1)[0].cursor,'one');
  a.conn.pause();await flush();
  assert.equal(streams[0].closed,true);
  assert.equal(streams.length,3);
  assert.match(streams[2].url,/since=two$/);
  b.conn.stop();await flush();
  assert.equal(streams[2].closed,true);
  a.responses.push(delta('three',{reset:true}));
  await a.conn.resume();await flush();
  assert.equal(a.checks.at(-1),'?since=two');
  assert.equal(a.answers.at(-1)[0].reset,true);
  assert.match(streams[3].url,/since=three$/);
  a.conn.pause();c.conn.pause();
});

test('a missing EventSource polls at the active and idle rates and stops on hide',async()=>{
  const h=harness(),{client,streams}=transport(h);
  let idle=0;
  const a=client({Source:undefined,idle:()=>idle});
  await a.conn.resume();await flush();
  assert.equal(a.checks.length,1);
  await h.advance(2999);assert.equal(a.checks.length,1);
  idle=300000;
  await h.advance(1);assert.equal(a.checks.length,2);
  await h.advance(14999);assert.equal(a.checks.length,2);
  await h.advance(1);assert.equal(a.checks.length,3);
  a.conn.pause();await h.advance(60000);
  assert.equal(a.checks.length,3);
  assert.equal(streams.length,0);
});

test('socket errors close native reconnection and retry with growing waits',async()=>{
  const h=harness(),{client,streams}=transport(h);
  const a=client({locks:undefined});
  await a.conn.resume();
  for(const [i,status,delay] of [[0,429,2000],[1,501,4000]]){
    a.responses.push(Object.assign(new Error('stream unavailable'),{status}));
    const stream=streams[i];stream.onerror();await flush();
    assert.equal(stream.closed,true);
    await h.advance(delay-1);assert.equal(streams.length,i+1);
    await h.advance(1);assert.equal(streams.length,i+2);
  }
  streams[2].onopen();
  const reads=a.checks.length;
  await h.advance(12000);
  assert.equal(a.checks.length,reads);
  assert.equal(h.liveDelay(0,0),1600);
  assert.equal(h.liveDelay(0,1),2400);
  assert.equal(h.liveDelay(20,0),40000);
  assert.equal(h.liveDelay(20,1),60000);
  a.conn.pause();
});

test('a silent stream is checked at 40 seconds and falls back on a missed change',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client({channel:null});
  await a.conn.resume();streams[0].onopen();
  await h.advance(39999);assert.equal(a.checks.length,1);
  await h.advance(1);assert.equal(a.checks.length,2);
  await h.advance(59999);assert.equal(a.checks.length,2);
  a.responses.push(delta('missed',{types:['Invoice']}));
  await h.advance(1);
  assert.equal(a.checks.length,3);
  assert.equal(streams[0].closed,true);
  assert.equal(a.answers.at(-1)[0].cursor,'missed');
  await h.advance(2000);
  assert.match(streams[1].url,/since=missed$/);
  a.conn.pause();
});

test('a live answer overtaking a JSON check keeps its cursor and any missing types',async()=>{
  const h=harness(),{client,streams}=transport(h);
  let finish;
  const a=client({channel:null,get:query=>query?new Promise(resolve=>{finish=resolve}):Promise.resolve(delta('one'))});
  await a.conn.resume();streams[0].onopen();
  await h.advance(40000);
  streams[0].emit('live',delta('three',{types:['Invoice'],unread:3}));
  finish(delta('two',{types:['Payment'],unread:2}));await flush();
  assert.equal(streams[0].closed,true);
  assert.deepEqual([...a.answers.at(-1)[0].types],['Payment']);
  assert.equal(a.answers.at(-1)[0].cursor,'three');
  assert.equal(a.answers.at(-1)[0].unread,3);
  a.conn.pause();
});

test('end checks immediately, recovers a reset once, and stops quietly on 401',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client(),b=client();
  a.responses.push(delta('one',{reset:true}));
  await a.conn.resume();await b.conn.resume();
  assert.equal(a.checks[0],'');
  assert.match(streams[0].url,/since=one$/);
  a.responses.push(delta('restart',{reset:true}));
  streams[0].emit('end');await flush();
  assert.equal(a.checks.at(-1),'?since=one');
  assert.equal(b.answers.filter(([w])=>w.reset).length,1);
  await h.advance(2000);
  assert.match(streams[1].url,/since=restart$/);
  a.responses.push(Object.assign(new Error('unauthorized'),{signIn:true}));
  streams[1].emit('end');await flush();
  assert.equal(a.revoked(),1);
  assert.equal(b.revoked(),1);
  await a.conn.resume();await h.advance(60000);
  assert.equal(streams.length,2);
});

test('paced fallback checks only when due and notices input and employee pages',async()=>{
  const h=harness(),{client}=transport(h);
  let idle=0,busy=false;
  const a=client({Source:undefined,idle:()=>idle,busy:()=>busy});
  for(let i=0;i<12;i++)a.responses.push(delta(String(i),{poll_seconds:15}));
  await a.conn.resume();
  await h.advance(3000);
  assert.equal(a.checks.length,1);
  await h.advance(12000);
  assert.equal(a.checks.length,2);
  await h.advance(15000);
  assert.equal(a.checks.length,3);
  idle=300000;
  await h.advance(59999);
  assert.equal(a.checks.length,3);
  await h.advance(1);
  assert.equal(a.checks.length,4);
  await h.advance(20000);
  idle=0;
  a.conn.activity();
  await h.advance(3000);
  assert.equal(a.checks.length,5);
  busy=true;
  await h.advance(3000);
  assert.equal(a.checks.length,6);
  a.conn.pause();
});

test('overview work waits five minutes only with a server pace',async()=>{
  for(const seconds of [undefined,15]){
    const h=harness({screen:null,ftimer:null,document:{getElementById:()=>null},listSequence:{invalidate(){}},meta:{},location:{hash:''},lastHash:'',liveVisible:()=>true});
    h.run(section('function liveScreen(', 'function liveInteraction('));
    let calls=0;
    const page=h.run('liveScreen([],30000,true)');
    page.refresh=()=>{calls++};
    h.run('livePollSeconds='+seconds);
    page.work.request();await flush();
    page.work.request();await h.advance(30000);
    assert.equal(calls,seconds?1:2);
    await h.advance(270000);assert.equal(calls,2);
  }
});

test('remembered counts share filters across pages and expire once per screen',async()=>{
  const h=harness({URLSearchParams}),cache=h.listTotals();
  let calls=0;
  const page={active:()=>true,work:{request(){calls++}}};
  function read(query,quiet,expected,data){
    const params=new URLSearchParams(query);
    const finish=cache.read('/records/Deal',params,quiet,page);
    assert.equal(params.has('quick_total'),expected);
    return finish(data);
  }
  read('q=a&stage=Won&limit=1',false,false,{total:20});
  assert.equal(read('stage=Won&q=a&offset=20&sort=x&fields=id&labels=1',true,true,{items:[{}],next_offset:21}),22);
  assert.equal(read('stage=Won&q=a',true,true,{items:[{}]}),20);
  read('q=b',true,false,{total:3000});
  await h.advance(60000);assert.equal(calls,1);
  read('stage=Won&q=a',true,false,{total:19});
  read('q=b',true,true,{items:[{}]});
  cache.clear();
  read('q=b',true,false,{total:2999});
  for(let i=0;i<50;i++)read('q='+i,false,false,{total:i});
  read('q=b',true,false,{total:1});
});

test('writes through api clear remembered counts and invalidate reads in flight',async()=>{
  const h=harness({URLSearchParams,A:'/api',screenTiming:{start(){},end(){}},ui:{appBanner(){}},
    fetch:async()=>({ok:true,json:async()=>({})})});
  h.run(section('async function api(', 'const main=document'));
  const read=h.run('listCounts.read'),query=new URLSearchParams();
  read('/records/Deal',query,false)({total:3000});
  await h.run("api('GET','/records/Deal')");
  const finish=read('/records/Deal',query,true);
  assert.equal(query.get('quick_total'),'1');
  await h.run("api('PATCH','/records/Deal/d1',{})");
  finish({total:3000});
  read('/records/Deal',query,true);
  assert.equal(query.has('quick_total'),false);
});

test('a quiet count completed during a write expires when the write ends',async()=>{
  for(const outcome of ['saved','refused','offline']){
    let complete;
    const h=harness({URLSearchParams,A:'/api',screenTiming:{start(){},end(){}},ui:{appBanner(){}},offlineBanner:'',
      fetch:(_,o)=>o.method==='GET'?{ok:true,json:async()=>({total:3000})}:new Promise((resolve,reject)=>{
        complete=()=>outcome==='offline'?reject(new Error('offline')):resolve({ok:outcome==='saved',status:403,json:async()=>({})});
      })});
    h.run(section('async function api(', 'const main=document'));
    const write=h.run("api('PATCH','/records/Deal/d1',{})");
    const read=h.run('listCounts.read'),params=new URLSearchParams();
    const finish=read('/records/Deal',params,true);
    finish(await h.run("api('GET','/records/Deal')"));
    read('/records/Deal',params,true);
    assert.equal(params.get('quick_total'),'1');
    complete();
    if(outcome==='saved')await write;else await assert.rejects(write);
    read('/records/Deal',params,true);
    assert.equal(params.has('quick_total'),false,outcome);
  }
});

test('chat clears remembered totals at both ends of a write and keeps them on reads',async()=>{
  const embedded=fs.readFileSync(`${__dirname}/../crates/basewright-core/src/mcp/embedded.js`,'utf8');
  let clears=0,complete;
  const result={id:'d1'},failure=Error('refused');
  const api=vm.runInNewContext(embedded.slice(embedded.indexOf('function api('),embedded.indexOf('function preference('))+';api',{
    listCounts:{clear(){clears++}},
    toolData:name=>name==='workspace_read'?Promise.resolve(result):new Promise((resolve,reject)=>{
      complete=ok=>ok?resolve(result):reject(failure);
    })
  });
  for(const ok of [true,false]){
    clears=0;
    const pending=api('PATCH','/records/Deal/d1');
    assert.equal(clears,1);
    assert.equal(await api('GET','/records/Deal'),result);
    assert.equal(clears,1);
    complete(ok);
    if(ok)assert.equal(await pending,result);
    else await assert.rejects(pending,e=>e===failure);
    assert.equal(clears,2);
  }
  assert.throws(()=>api('PUT','/unknown'),/unavailable in chat/);
});

test('quiet list loads keep the number stable and recount even without a second hint',async()=>{
  const requests=[];
  const h=harness({URLSearchParams,DateClass:Date,ps:()=>1,listFields:()=>['id'],cols:()=>[],liveVisible:()=>true,liveInteraction:()=>false,
    api:async(m,path)=>get(path),quietGet:get});
  function get(path){
    requests.push(path);
    return {items:[{id:'a'}],next_offset:1,...(path.includes('quick_total')?{}:{total:3000})};
  }
  h.run(`const now=Date.now;Date=class extends DateClass{static now(){return now()}};let screen={active:()=>true,work:{request:()=>load(false,true)}},cur='Deal',off=0,rows=[],filt='',filters={},sort=null,labs={},total=0;
    `+section('let listShown=', '// The address says'));
  await h.run('load(false)');
  assert.equal(await h.run('load(false,true)'),false);
  assert.match(requests[1],/quick_total=1/);
  assert.equal(h.run('total'),3000);
  await h.advance(299999);assert.equal(requests.length,2);
  await h.advance(1);assert.equal(requests.length,3);
  assert.doesNotMatch(requests[2],/quick_total/);
});

test('overview remembers separate counts and its Refresh button counts immediately',async()=>{
  const calls=[],numbers=[];
  let refresh,button,stale=false,requested=0,paints=0;
  const metrics={replaceChildren(){numbers.length=0;paints++},append(n){numbers.push(n)}};
  function el(tag,cls,children){
    if(cls==='overview-metrics')return metrics;
    if(cls==='overview-metric')return children[1].children[1];
    if(tag==='strong')return children;
    return {children,append(){},replaceChildren(){}};
  }
  const page={active:()=>true,work:{request(){requested++}}};
  function get(path){
    if(path.startsWith('/inbox')){
      if(stale)h.run('inboxRevision++;inbox.n=2');
      return {items:[],count:stale?1:2,can_approve:true};
    }
    calls.push(path);
    return path.includes('quick_total')?{items:[{}],next_offset:1}:{total:path.includes('stage=')?4:3000};
  }
  const h=harness({URLSearchParams,meta:{entities:{Deal:{lifecycle:{initial:'New',field:'stage'}}}},firstEntity:()=> 'Deal',
    fdef:()=>({type:'enum'}),calendarViews:[],liveScreen:()=>page,calToday:()=>'',calFmt:()=>'',main:el(),
    ui:{el,icon:el,pageHeader:el,button:o=>{button=o.onClick},busy:(_,run)=>run(),link:el},
    livePageReady:(_,run)=>{refresh=run},liveInteraction:()=>false,inboxRevision:0,inbox:{n:0},setInbox(){},
    api:async(m,path)=>get(path),quietGet:get,etitle:x=>x,humanEnum:x=>x});
  h.run(section('async function workspaceOverview(', 'async function calendarPage('));
  await h.run('workspaceOverview()');
  await refresh();
  assert.deepEqual(calls.map(s=>s.includes('quick_total')), [false,false,true,true]);
  await button({});
  assert.ok(calls.slice(-2).every(s=>!s.includes('quick_total')));
  await h.advance(60000);await refresh();
  assert.deepEqual(calls.slice(-2).map(s=>s.includes('quick_total')),[true,false]);
  const previousRequests=requested;
  stale=true;
  await button({});
  assert.deepEqual(numbers,['3000','4']);
  assert.equal(requested,previousRequests+1);
  stale=false;
  await refresh();
  assert.deepEqual(numbers,['3000','4','2']);
  const before=paints;
  await refresh();
  assert.equal(paints,before);
});

test('a failed first check waits for a stream decision, then polling can restore streaming',async()=>{
  for(const seconds of [undefined,15]){
    const h=harness(),{client,streams}=transport(h),a=client();
    a.responses.push(new Error('offline'),delta('two',{stream:false,poll_seconds:seconds}),delta('three'));
    await a.conn.resume();
    await h.advance(3000);
    assert.equal(a.checks.length,2);
    assert.equal(streams.length,0);
    await h.advance((seconds||3)*1000);
    assert.equal(streams.length,1);
    assert.match(streams[0].url,/since=three$/);
  }
});

test('an error followed by stream false cancels retries and keeps checking',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client();
  await a.conn.resume();
  assert.equal(streams.length,1);
  streams[0].onopen();
  for(let i=0;i<6;i++)a.responses.push(delta(String(i),{stream:false}));
  streams[0].onerror();await flush();
  await h.advance(15000);
  assert.equal(streams[0].closed,true);
  assert.equal(streams.length,1);
  assert.equal(a.checks.length,7);
});

test('only the new leader opens a stream when support returns',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client(),b=client();
  for(const tab of [a,b]){
    tab.responses.push(delta('one',{stream:false}));
    await tab.conn.resume();
  }
  await flush();
  assert.equal(streams.length,0);
  a.conn.pause();await flush();
  assert.equal(streams.length,0);
  await h.advance(3000);
  assert.equal(streams.length,1);
});

test('an overtaken check can withdraw streaming without any new hints',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client({locks:undefined});
  await a.conn.resume();
  streams[0].onopen();
  a.responses.push(delta('one',{stream:false}));
  a.conn.checkNow();
  streams[0].emit('live',delta('two'));
  await flush();
  assert.equal(streams[0].closed,true);
  a.conn.pause();
  a.responses.push(new Error('offline'));
  await a.conn.resume();
  assert.equal(streams.length,1);
});

test('returning to a known stream survives a failed resume check',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client();
  a.responses.push(delta('known',{poll_seconds:60}),new Error('offline'));
  await a.conn.resume();
  a.conn.pause();await flush();
  await a.conn.resume();await flush();
  assert.equal(streams.length,2);
  assert.match(streams[1].url,/since=known$/);
});

test('a successful check after a stream error still waits for the retry',async()=>{
  const h=harness(),{client,streams}=transport(h),a=client();
  await a.conn.resume();
  streams[0].onerror();await flush();
  assert.equal(a.checks.length,2);
  await h.advance(1999);assert.equal(streams.length,1);
  await h.advance(1);assert.equal(streams.length,2);
});

test('jobs reads stay on pace across 600 uneven minute ticks',async()=>{
  for(const seconds of [undefined,15]){
    let tick=0;
    const jitter=()=>++tick%2?-4:6;
    const h=appHarness(undefined,jitter);
    await h.advance(12345);
    h.run("can=()=>true;livePollSeconds="+seconds+";poll()");
    await flush();
    const count=()=>h.reads.filter(path=>path==='/connectors/jobs').length;
    assert.equal(count(),1);
    for(let i=1;i<=600;i++){
      await h.advance(i===1?60000-12345-4:60000+(i%2?-4:6));
      assert.equal(count(),1+Math.floor(i/(seconds?5:1)),'tick '+i);
    }
    h.run('poll()');await flush();
    assert.equal(count(),seconds?121:602);
  }
});

test('automatic jobs reads skip a missing host while explicit reads stay immediate',async()=>{
  for(const seconds of [undefined,15]){
    const h=appHarness();
    h.run("can=()=>true;meta.background_jobs=false;livePollSeconds="+seconds+";poll()");
    await h.advance(300000);
    assert.deepEqual(h.reads,[]);
    h.run('pollJobs()');await flush();
    assert.deepEqual(h.reads,['/connectors/jobs']);
  }
});
