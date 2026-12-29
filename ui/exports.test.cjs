// Exercise the built-in export form with the same UI surface as the list.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(__dirname + '/index.html', 'utf8');
const source = html.slice(html.indexOf('function exportDialog('),html.indexOf('async function render('));

function harness(api,background=false) {
  const controls = {}, downloads = [], messages = [], revoked = [], actions = [];
  let dialog, blob;
  const meta = {background_exports:background,exports:{
    text:{title:'Rows',format:'csv',filters:['state','note']},
    sheet:{format:'xlsx',filters:['enabled']},
  }};
  function el(tag, props) {
    return {
      tag,...props,isConnected:true,replaceChildren(){},append(){},remove(){},
      click(){downloads.push({filename:this.download,blob})},
    };
  }
  const ui = {
    el, input:props=>el('input',props), select:props=>({control:el('select',props)}),
    button:opts=>el('button',{...opts,querySelector(){return this}}),
    field:({label,control})=>{controls[label]=control.control||control;return{el:el('label')}},
    dialog:opts=>dialog={...opts,el:el('dialog'),close(){this.el.isConnected=false}},
    formError:()=>({clear(){},set:s=>messages.push(s)}),toast:(s,o)=>{messages.push(s);actions.push(o?.action)},
    busy:(_,work)=>{dialog.pending=work()},
  };
  const h = vm.createContext({
    uiText:key=>key,
    cur:"Item",ui,meta,api,$:el,Blob,atob,document:{body:el('body')},setTimeout:fn=>fn(),
    URL:{createObjectURL(b){blob=b;return 'blob:fake'},revokeObjectURL:url=>revoked.push(url)},
    filters:{state:'Open',unrelated:'private'},ftitle:(_,k)=>k,etitle:e=>e,humanEnum:v=>v,
    fdef:(_,key)=>({state:{type:'enum',values:['Open','Closed']},enabled:{type:'bool'}}[key]),
  });
  vm.runInContext(source+"\nexportDialog('Item',Object.entries(meta.exports))",h);
  return {controls,downloads,messages,actions,dialog,revoked,submit(){
    dialog.form.onsubmit({preventDefault(){}});
    return dialog.pending;
  }};
}

test('only declared nonblank filters are posted, UTF-8 and CRLF survive download',async()=>{
  const calls=[],content='Å,B\r\n';
  const h=harness(async (method,url,args)=>{
    calls.push([method,url,{...args}]);
    return {content,filename:'rows.csv',mime:'text/csv',rows:1};
  });
  await h.submit();
  assert.deepEqual(calls,[['POST','/exports/text',{state:'Open'}]]);
  assert.equal(h.downloads[0].filename,'rows.csv');
  // the mark Excel needs to read the letters right (`text()` would hide it)
  assert.equal(Buffer.from(await h.downloads[0].blob.arrayBuffer()).toString('utf8'),'\ufeff'+content);
  assert.deepEqual(h.revoked,['blob:fake']);
  assert.equal(h.dialog.el.isConnected,false);
});

test('a list in plain letters and other text formats are saved as the server wrote them',async()=>{
  for(const [content,mime] of [['A,B\r\n','text/csv'],['{"name":"陈美玲"}','application/json'],['\ufeff陈','text/plain']]){
    const h=harness(async()=>({content,filename:'rows.txt',mime,rows:1}));
    await h.submit();
    assert.equal(Buffer.from(await h.downloads[0].blob.arrayBuffer()).toString('utf8'),content);
  }
});

test('changing export discards old filters and binary files are decoded',async()=>{
  const bytes=Buffer.from([80,75,0,128,255]);
  const h=harness(async (method,url,args)=>{
    assert.equal(url,'/exports/sheet');
    assert.deepEqual({...args},{enabled:'false'});
    return {encoding:'base64',content:bytes.toString('base64'),filename:'data.xlsx',rows:5};
  });
  h.controls.Export.value='sheet';
  h.controls.Export.onchange();
  h.controls.enabled.value='false';
  await h.submit();
  assert.deepEqual(Buffer.from(await h.downloads[0].blob.arrayBuffer()),bytes);
});

test('failed or dismissed requests never download a file',async()=>{
  const h=harness(async()=>{throw Error('Access changed')});
  await h.submit();
  assert.equal(h.downloads.length,0);
  assert.equal(h.controls.Export.disabled,false);
  assert.deepEqual(h.messages,['Access changed']);
  const other=harness(async()=>({content:'anything'}));
  const pending=other.submit();
  other.dialog.close();
  await pending;
  assert.equal(other.downloads.length,0);
});

test('a queued response links directly to the job and never saves an empty file', async()=>{
  const h=harness(async()=>({id:'export/1',status:'queued'}),true);
  await h.submit();
  assert.equal(h.dialog.el.isConnected,false);
  assert.equal(h.downloads.length,0);
  assert.equal(h.actions[0].href,'#/Downloads/export%2F1');
});

function pageHarness({items=[],available=[],native=true,queue=true,api}={}){
  let active=true,requests=0,refresh,table,tabs;
  const calls=[],errors=[],paths=[],downloads=[];
  function node(tag,cls,content,attrs){
    return {tag,children:[content].flat(),...attrs,isConnected:true,append(){},replaceChildren(){}};
  }
  const ui={
    el:node,button:o=>o,chip:o=>o,segmented:o=>tabs=o,table:o=>{table=o;return {el:node('table')}},
    formError:()=>({set:s=>errors.push(s),clear(){}}),busy:(_,run)=>run(),
    toolbar(){},pageHeader(){},skeleton(){},empty(){},toast(){},banner(){},
  };
  const ctx=vm.createContext({
    uiText:key=>key,
    ui,main:node('div'),cur:'Downloads',etitle:x=>x,when:t=>t,bytes:b=>b+' B',go:url=>paths.push(url),
    meta:{exports:Object.fromEntries(available.map(d=>[d.name,d])),background_exports:native,export_queue:queue},
    screen:{active:()=>active,work:{request(){requests++}}},
    livePageReady:(_,run)=>{refresh=run},liveEqual:(x,y)=>JSON.stringify(x)===JSON.stringify(y),
    keepView:(_,draw)=>draw(),liveInteraction:()=>false,quietGet:async()=>({items:items.slice(),available}),
    async api(method,path,body){
      calls.push({method,path,body});
      if(method==='GET'&&path==='/downloads')return {items:items.slice(),available};
      return api(method,path,body);
    }
  });
  vm.runInContext(source,ctx);
  ctx.saveExport=result=>downloads.push(result);
  return {calls,paths,errors,downloads,load:id=>ctx.downloadsPage(id),refresh:()=>refresh(),
    leave:()=>{active=false},definitions:()=>ctx.exportDefinitions('entity_list','Item'),
    tabs:()=>tabs,requests:()=>requests,rows:()=>table.rows,cell:(i,key)=>table.cell(table.rows[i],{key}),
    action:i=>table.cell(table.rows[i],{key:3}).children[0]};
}

test('the catalogue honors placement and suppresses background-only reports on unsupported hosts',async()=>{
  const available=[
    {name:'a',entity:'Item',placement:['entity_list'],execution:'immediate'},
    {name:'b',entity:'Item',placement:['downloads'],execution:'immediate'},
    {name:'c',entity:'Item',execution:'background'},
    {name:'d',entity:'Other',execution:'auto'},
  ];
  const local=pageHarness({available,native:false});
  await local.load();
  assert.deepEqual(Array.from(local.rows(),x=>x.name),['b','d']);
  assert.deepEqual(Array.from(local.definitions(),x=>x[0]),['a']);
  assert.equal(local.calls.length,0);
  // a host with no queue at all makes every file straight away
  const worker=pageHarness({available,native:false,queue:false});
  await worker.load();
  assert.deepEqual(Array.from(worker.rows(),x=>x.name),['b','c','d']);
  assert.deepEqual(Array.from(worker.definitions(),x=>x[0]),['a','c']);
  const native=pageHarness({available});
  await native.load('available');
  assert.deepEqual(Array.from(native.rows(),x=>x.name),['b','c','d']);
  assert.deepEqual(Array.from(native.definitions(),x=>x[0]),['a','c']);
  native.tabs().onChange('history');
  assert.deepEqual(native.paths,['#/Downloads']);
});

test('pending work polls until ready, pins the requested job and rechecks the file on download',async()=>{
  const items=[{id:'gone',status:'expired'},{id:'a/b',status:'running',progress:45}];
  const h=pageHarness({items,api:async()=>({filename:'report.csv',content:'test'})});
  await h.load('a/b');
  assert.equal(h.rows()[0].id,'a/b');
  assert.equal(h.cell(0,1).children[0].label,'Running · 45%');
  assert.equal(h.cell(1,3),'—');
  assert.equal(h.requests(),1);
  items[1]={id:'a/b',status:'ready'};
  await h.refresh();
  assert.equal(h.requests(),1);
  assert.equal(h.action(0).label,'Download');
  await h.action(0).onClick();
  assert.equal(h.calls.at(-1).path,'/downloads/a%2Fb');
  assert.equal(h.downloads[0].content,'test');
});

test('cancel and retry use job-specific actions and unavailable jobs cannot be downloaded',async()=>{
  const items=['queued','failed','cancelled','revoked'].map(status=>({status,id:status}));
  const h=pageHarness({items,api:async()=>({id:'new',status:'queued'})});
  await h.load();
  assert.equal(h.action(0).label,'Cancel');
  await h.action(0).onClick();
  assert.equal(h.calls.at(-2).method,'POST');
  assert.equal(h.calls.at(-2).path,'/downloads/queued/cancel');
  assert.equal(h.calls.at(-1).path,'/downloads');
  assert.equal(h.action(2).label,'Retry');
  await h.action(1).onClick();
  assert.equal(h.calls.at(-1).path,'/downloads/failed/retry');
  assert.equal(h.paths[0],'#/Downloads/new');
  assert.equal(h.cell(3,3),'—');
});

test('late or denied file responses do not initiate downloads',async()=>{
  const items=[{id:'file',status:'ready'}];
  const h=pageHarness({items,api:async()=>{throw Error('No longer available')}});
  await h.load();
  await h.action(0).onClick();
  assert.deepEqual(h.errors,['No longer available']);
  assert.deepEqual(h.downloads,[]);
  const other=pageHarness({items,api:async()=>({filename:'late'})});
  await other.load();
  const pending=other.action(0).onClick();
  other.leave();
  await pending;
  assert.deepEqual(other.downloads,[]);
});
