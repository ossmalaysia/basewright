const {test} = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');
const {recordDom, recordSource, section} = require('./record-test-support.cjs');

const helpers = section('// chart-helpers:start', '// chart-helpers:end');
const pure = vm.createContext({URLSearchParams, uiText:(key,v)=>key.replace('{name}',v)});
vm.runInContext(helpers,pure);

test('answer drills use the tile view, typed groups, dates and exact filters',()=>{
  const adapter=require('node:fs').readFileSync(__dirname+'/../crates/basewright-core/src/mcp/embedded.js','utf8');
  const args=vm.runInNewContext('('+adapter.slice(adapter.indexOf('function viewArgs('),adapter.indexOf('// The host'))+')');
  const p=pure.chartDrill({group_by:['paid','customer','month(date)','n'],date:{from:'2026-01-01',to:'2026-01-31'},
    filters_applied:{owner:'a+b',open:false}},{paid:false,customer:null,'month(date)':'2026-01',n:0});
  assert.deepEqual(JSON.parse(JSON.stringify(args('sales',p))),{
    name:'sales',group:{paid:false,customer:null,'month(date)':'2026-01',n:0},
    from:'2026-01-01',to:'2026-01-31',filters:{owner:'a+b',open:'false'}
  });
  assert.deepEqual(JSON.parse(JSON.stringify(args('sales',new URLSearchParams({'group.id':'"a"','period':'all'})))),
    {name:'sales',group:{id:'a'},period:'all'});
});

test('record sheets request only readable currency fields',()=>{
  const fields={amount:{type:'money',currency:'code'},code:{type:'text'}};
  const requested=()=>pure.summaryRecordFields(['amount'],k=>fields[k]);
  assert.equal(requested(),'id,amount,code');
  delete fields.code;
  assert.equal(requested(),'id,amount');
  fields.amount.currency='MYR';
  assert.equal(requested(),'id,amount');
});

test('only a joined caption loses its final stop',()=>{
  assert.equal(pure.summaryCaption('Overdue.',[null]),'Overdue.');
  assert.equal(pure.summaryCaption('Overdue.',['Any period']),'Overdue · Any period');
  assert.equal(pure.summaryCaption('逾期。',['所有期间']),'逾期 · 所有期间');
});

test('round scales cover zero, a single point, both signs and wide exponents',()=>{
  for(const values of [[],[0],[5],[-27],[-4.3,7.1],[1e-12],[-9e17,4e18],[1e-200,2e-200]]){
    const ticks = Array.from(pure.chartTicks(values));
    assert.ok(ticks.includes(0));
    assert.ok(ticks[0]<=Math.min(...values,0));
    assert.ok(ticks.at(-1)>=Math.max(...values,0));
    assert.ok(ticks.length>=2 && ticks.length<=7);
    const step=ticks[1]-ticks[0];
    for(let i=1;i<ticks.length;i++)assert.ok(Math.abs((ticks[i]-ticks[i-1])/step-1)<1e-10);
  }
  assert.equal(pure.chartShort(9999,'en-US'),'9,999');
  assert.equal(pure.chartShort(-150000,'en-US'),'-150K');
  assert.equal(pure.chartShort(10000,'en-US'),'10K');
});

test('measured labels fit both margins, including a lone point and very narrow plots',()=>{
  const measure=s=>Array.from(s).length*8;
  assert.equal(pure.chartFit('Invoice',32,measure),'Inv…');
  assert.equal(pure.chartFit('Invoice',4,measure),'');
  assert.equal(pure.chartFit('开票日期',32,measure),'开票日期');
  for(const w of [16,130,297,870])for(const n of [1,2,12,90,400]){
    const labels=pure.chartLabels(w,Array(n).fill('September 2026'),measure);
    let end=0;
    for(const {x,name} of labels){
      const half=measure(name)/2;
      assert.ok(x-half>=end && x+half<=w);
      end=x+half;
    }
    if(n===1&&w>=measure('September 2026'))assert.equal(labels[0].x,w/2);
    if(w<measure('September 2026'))assert.equal(labels.length,0);
    for(const a of labels)assert.equal(a.name,'September 2026');
  }
});

test('one palette per dimension retains the first choice or appearance order',()=>{
  const map=new Map();
  assert.equal(pure.chartColour(map,'won',['open','lost','won']),3);
  assert.equal(pure.chartColour(map,'lost'),2);
  assert.equal(pure.chartColour(map,null,[],true),'other');
  assert.equal(pure.chartColour(map,'won',[],false,true),1);
  const seen=new Map();
  assert.deepEqual(['c','a','c','b'].map(k=>pure.chartColour(seen,k)),[1,2,1,3]);
});

test('currencies follow engine record counts, rows and margins keep their order',()=>{
  const rows=[{c:'USD',v:9},{c:'MYR',v:1},{c:'MYR',v:8}];
  const parts=pure.chartParts({currency_fields:['c'],rows,totals:[{c:'USD',_records:2},{c:'MYR',_records:20}],axis_totals:[{c:'USD',v:9}]});
  assert.equal(parts[0].currency,'MYR');
  assert.deepEqual(Array.from(parts[0].rows),rows.slice(1));
  assert.equal(parts[1].axis_totals[0].v,9);
  assert.equal(parts[0].total.v,undefined);
});

test('period names and line keys use returned dates and stop comparisons at today',()=>{
  assert.equal(pure.chartPeriod('last_12_months'),'Last 12 months');
  assert.equal(pure.chartPeriod('last_quarter'),'Last quarter');
  const date={from:'2026-01-01',to:'2026-12-31',compared_to:'2026-12-26'};
  const prev={from:'2025-01-01',to_date:'2025-12-26'};
  assert.deepEqual(Array.from(pure.chartPeriods(date,prev)),['2026','2025']);
  const old={from:'2025-12-01',to_date:'2025-12-26'};
  assert.deepEqual(Array.from(pure.chartPeriods(date,old,(a,b)=>a+' / '+b)),['2026-01-01 / 2026-12-31','2025-12-01 / 2025-12-26']);
  assert.equal(pure.chartPeriods(date,null).length,0);
});

test('the reported change includes the compared value even if it is zero',()=>{
  const row={_previous:{x:163900},_change:{x:12.4}};
  const change=(m={})=>pure.chartChange(row,{name:'x',...m},n=>n.toLocaleString('en-US'),'en-US');
  assert.equal(change(),'↑ 12.4% from 163,900');
  row._compared={x:0};
  row._change.x=-4.1;
  assert.equal(change({change:'points'}),'↓ 4.1 points 0 up to today, from 163,900');
  delete row._compared;
  row._change.x=null;
  assert.equal(change(),'from 163,900');
  row._previous.x=null;
  assert.equal(change(),'');
});

test('drill uses exact scalar keys and answered bounds, skips gaps and folded groups',()=>{
  const data={date:{period:'this_month',from:'2026-12-01',to:'2026-12-31'},group_by:['paid','customer','month(date)']};
  const row={paid:false,customer:null,'month(date)':'2026-12',_records:3};
  const p=pure.chartDrill(data,row);
  assert.deepEqual(Object.fromEntries(p),{'group.paid':'false','group.customer':'null','group.month(date)':'"2026-12"',from:data.date.from,to:data.date.to});
  for(const r of [{...row,_records:0},{...row,_other:true},{paid:true},null])assert.equal(pure.chartDrill(data,r),null);
  assert.equal(pure.chartDrill({...data,date:{period:'all'}},row).get('period'),'all');
});

test('stack drawing separates negative values, breaks at null and leaves rows intact',()=>{
  const cells=new Map([5,-7,null,2,-3].map((x,i)=>[i,{x}]));
  const result=pure.chartBands(cells,'x',[0,1,2,3,4],true);
  assert.deepEqual(Array.from(result,b=>b&&[b.start,b.end]),[[0,5],[0,-7],null,[5,7],[-7,-10]]);
  assert.equal(cells.get(2).x,null);
});

test('all six theme blocks carry the approved palette',()=>{
  const fs=require('node:fs');
  const plan=fs.readFileSync(__dirname+'/../docs/plans/view-screens.md','utf8');
  const palette=plan.split('\n').filter(line=>line.startsWith('| `--color-series-')).map(line=>line.split('|').slice(1,-1).map(x=>x.trim().replaceAll('`','')));
  assert.equal(palette.length,9);
  const blocks=section('/* tokens:start','/* tokens:end').split('}').filter(b=>b.includes('--color-series-1:'));
  assert.equal(blocks.length,6);
  for(const [i,index] of [1,2,2,3,4,4].entries())for(const entry of palette)assert.ok(blocks[i].includes(entry[0]+':'+entry[index]+';'));
});

test('targets do not take the middle of another bar at phone or desktop widths',()=>{
  const contains=({x,y,width,height},cx,cy)=>cx>=x&&cx<x+width&&cy>=y&&cy<y+height;
  const check=boxes=>{
    for(const [i,{fill:r,hit}] of boxes.entries()){
      const cx=r.x+r.width/2,cy=r.y+r.height/2;
      assert.ok(contains(hit,cx,cy));
      assert.deepEqual(boxes.flatMap((b,j)=>contains(b.hit,cx,cy)?[j]:[]),[i]);
    }
  };
  for(const [width,n,series] of [[300,90,1],[978,90,1],[340,4,3],[340,12,3]]){
    const slot=width/n,lanes=pure.chartBarGroup(slot,series,24,2);
    const boxes=Array.from({length:n*series},(_,i)=>pure.chartBarBox(
      (Math.floor(i/series)+.5)*slot+lanes[i%series].offset,lanes[i%series],205,36,44,2,false,false));
    check(boxes);
    boxes.forEach(({hit},i)=>{
      const lane=lanes[i%series],mid=(Math.floor(i/series)+.5)*slot+lane.offset;
      assert.ok(hit.x>=mid-lane.before-1e-8);
      assert.ok(hit.x+hit.width<=mid+lane.after+1e-8);
    });
  }
  for(const side of [false,true]){
    const edges=[0,.25,2,3,7,8,68];
    const bars=edges.slice(1).map((v,i)=>pure.chartBarBox(78,pure.chartBarGroup(52,1,24,2)[0],edges[i],v,44,2,true,side));
    check(bars);
    check(Array.from({length:12},(_,i)=>pure.chartBarBox(22+i*44,pure.chartBarGroup(44,1,18,2)[0],88,90,44,2,false,side)));
  }
});

test('a pointer between points selects the nearest current point in either paint order',()=>{
  const pts=[{x:22,y:60},{x:22,y:66},{x:65,y:66}];
  for(const order of [pts,pts.slice().reverse()]){
    for(const p of pts)assert.equal(pure.chartNearest(order,p.x,p.y),p);
    assert.equal(pure.chartNearest(order,42,61),pts[0]);
    assert.equal(pure.chartNearest(order,42,64),pts[1]);
    assert.equal(pure.chartNearest(order,49,63),pts[2]);
    assert.equal(pure.chartNearest([],5,0),undefined);
  }
});

test('column annotations fit as a complete set, including the surrounding column heights',()=>{
  const labels=[{mid:10,half:9,at:50},{mid:30,half:9,at:60}];
  const apply=(a,b=[],n=2)=>pure.chartAnnotations(a,b,n,2,14);
  assert.equal(apply(labels).length,0);
  assert.equal(apply(labels,[],3).length,0);
  labels[1].at=100;
  assert.equal(apply(labels).length,2);
  assert.equal(apply(labels,[{mid:22,half:6,top:30,bottom:90}]).length,0);
  assert.equal(apply(labels,[{mid:22,half:6,top:120,bottom:160}]).length,2);
});

test('large choice lists allocate in observed order and keep colours after filtering',()=>{
  for(const n of [9,12]){
    const choices=Array.from({length:n},(_,i)=>'v'+i);
    const map=new Map(),ink=k=>pure.chartColour(map,k,choices);
    const seen=[choices[8],choices[0],choices.at(-1),...choices.slice(1,7)];
    const keys=[...new Set(seen)].slice(0,8);
    assert.deepEqual(keys.map(ink),[1,2,3,4,5,6,7,8]);
    assert.deepEqual([ink(choices[0]),ink(choices[8])],[2,1]);
    assert.equal(pure.chartColour(map,null,choices,true),'other');
  }
});

test('integer counts, compact amounts and percentages respect the space available',()=>{
  for(const values of [[1],[2],[3],[0,4,6],[-2,1],[6,7,8],[10001]])assert.ok(pure.chartTicks(values).every(Number.isInteger));
  assert.ok(pure.chartTicks([0,.73]).some(v=>!Number.isInteger(v)));
  assert.equal(pure.chartShort(61.75,'en-US',true),'61.8%');
  assert.equal(pure.chartDelta(28.58,{change:'points'},'en-US',1),'↑ 28.6 points');
  for(const width of [32,64,90]){
    const label=pure.chartAmount('184,200','184K',width,x=>x.length*8);
    assert.equal(label,width>=56?'184,200':'184K');
  }
});

function chartDom(){
  const {document,main,$}=recordDom();
  const sizes={bar:24,height:230,gap:2,hit:44,dot:4};
  document.createElement=tag=>{
    const el=$(tag);
    if(tag==='canvas')el.getContext=()=>({measureText:s=>({width:String(s).length*7})});
    return el;
  };
  const c=vm.createContext({$,document,main,Event:class{constructor(type){this.type=type}},meta:{entities:{}},URLSearchParams,ICONS:{},uiId:0,
    ResizeObserver:class {observe(){}},
    getComputedStyle:()=>({fontFamily:'sans-serif',getPropertyValue:k=>sizes[k.slice(8)]||12})});
  vm.runInContext([recordSource,section('// calendar-helpers:start','// calendar-helpers:end'),
    section('function workflowSvg(', '// Summaries use'),
    'const fieldName=(e,k)=>k,fdef=()=>null,fmt=(k,v)=>v,day=String,money=String;globalThis.ui=ui'
  ].join('\n'),c);
  return c;
}

const answer={layout:'bar',on:'Deal',label:'Value by month',currency_fields:[],group_by:['month(date)'],
  measures:[{name:'value',type:'number'},{name:'internal',hidden:true}],chart:{show:['value','internal']},
  totals:[{value:10}],records:3,rows:[{'month(date)':'2026-03',value:10,internal:991,_records:3}]};

test('one point, a gap, signed bars and a narrow plot redraw without invalid coordinates',()=>{
  const c=chartDom();
  for(const layout of ['line','bar'])for(const numbers of [[-1],[12,null,-5],Array(90).fill(0)]){
    const rows=numbers.map((value,i)=>({'day(date)':new Date(Date.UTC(2026,1,i+1)).toISOString().slice(0,10),value,_records:1}));
    const data={...answer,layout,rows,group_by:['day(date)']};
    const host=c.ui.viewChart({view:data,result:data});
    c.main.replaceChildren(host);
    const plot=host.querySelector('.chart-plot');
    for(const width of [302,960,198]){
      plot.clientWidth=width;
      host.chartReady();
      const svg=plot.querySelector('svg');
      for(const mark of svg.querySelectorAll('line,circle,rect,text')){
        assert.doesNotMatch(JSON.stringify(mark.attrs),/NaN|Infinity/);
        for(const key of ['r','width','height'])assert.ok(!(Number(mark.attrs[key])<0));
      }
      if(layout==='line'&&numbers.length<=3){
        assert.equal(svg.querySelectorAll('circle').length,numbers.filter(n=>n!=null).length*2);
        assert.equal(svg.querySelectorAll('line').filter(x=>x.attrs.class==='chart-path').length,0);
      }
    }
  }
});

test('table and embedded report exclude hidden fields and preserve the engine change',()=>{
  const c=chartDom();
  const row={...answer.rows[0],_change:{value:-10},_previous:{value:25},_compared:{value:22.5}};
  const data={...answer,rows:[row]};
  const chart=c.ui.viewChart({view:answer,result:data,state:{table:true}});
  assert.match(chart.textContent,/22.5 up to today, from 25/);
  assert.doesNotMatch(chart.textContent,/991|internal/);
  const report=c.chartReport(data);
  assert.equal(report.measures.length,1);
  assert.match(report.rows[0].value_label,/↓ 10% 22.5 up to today, from 25/);
  assert.equal(report.rows[0].internal_label,undefined);
  assert.equal(row.value_label,undefined);
});

test('the gallery renders every example with local data and the empty state',()=>{
  const c=chartDom();
  const samples=c.chartGallery();
  assert.equal(samples.length,9);
  assert.ok(samples.at(-1).textContent.includes('Nothing to show yet.'));
  assert.equal(samples.filter(card=>card.querySelector('.segmented')).length>=1,true);
});

test('the workspace compiles the same chart renderer, and the report keeps group and measure text',()=>{
  const fs=require('node:fs');
  const read=name=>fs.readFileSync(__dirname+'/'+name,'utf8');
  const mcp='../crates/basewright-core/src/mcp/';
  const shared=read('index.html').split('// mcp-shared:start').slice(1)
    .map(x=>x.split('// mcp-shared:end')[0]).join('');
  const chat=read(mcp+'chat.js');
  const adapter=read(mcp+'embedded.js').replace('/*thin-components*/',()=>shared)
    .replace('/*chat-controls*/',()=>chat);
  const page=read(mcp+'workspace.html').replace('/*embedded-adapter*/',()=>adapter);
  const script=page.split('<script>')[1].split('</script>')[0];
  new vm.Script(script);
  assert.ok(script.includes('ui.viewChart=function viewChart'));
  assert.ok(script.includes('chat.report(livePage,v,chartReport(data),card)'));
  const report=vm.runInNewContext('('+chat.slice(chat.indexOf('function reportData('),chat.indexOf('function report('))+')',
    {line:(label,value)=>label+': '+value});
  const c=chartDom();
  const data={...answer,rows:[{...answer.rows[0],_change:{value:23},_previous:{value:40},_compared:{value:49.2}}]};
  const output=report(answer.label,c.chartReport(data));
  assert.match(output.rows[0],/Mar.*value: 10 · ↑ 23% 49.2 up to today, from 40/);
  assert.doesNotMatch(output.rows[0],/991|internal/);
});

test('a dashboard answer labels visible rows and omits failed tiles and the total',()=>{
  const chat=require('node:fs').readFileSync(__dirname+'/../crates/basewright-core/src/mcp/chat.js','utf8');
  const c=chartDom();
  const report=vm.runInNewContext('('+chat.slice(chat.indexOf('function reportData('),chat.indexOf('function report('))+')',
    {line:(label,value)=>label+': '+value});
  const dashboard=vm.runInNewContext('('+chat.slice(chat.indexOf('function dashboardReport('),chat.indexOf('function button('))+')',
    {reportData:report,chartReport:c.chartReport,line:(label,value)=>label+': '+value,
      meta:{views:{owner:{label:'Overview',tiles:[{view:'sales',label:'Sales'}]}}}});
  const data={label:'Owner',tiles:[
    {view:'sales',label:'Revenue',result:{...answer,rows:[...answer.rows,{'month(date)':'2026-04',value:12,internal:992}]}},
    {view:'failed',label:'Failed',error:{message:'Unavailable'}},
    {view:'orders',label:'Orders',result:{measures:[{name:'count'},{name:'secret',hidden:true}],rows:[{count:3,secret:7}]}}
  ]};
  const output=dashboard('owner',data);
  assert.equal(output.title,'Overview');
  assert.equal(output.count,0);
  assert.equal(output.rows.length,3);
  assert.match(output.rows[0],/^Sales: .*Mar.*value: 10/);
  assert.match(output.rows[1],/^Sales: .*Apr.*value: 12/);
  assert.equal(output.rows[2],'Orders: count: 3');
  assert.doesNotMatch(output.rows.join(' '),/Failed|internal|991|992|secret/);
  assert.equal(dashboard('owner',{tiles:Array(60).fill(data.tiles[2])}).rows.length,51);
});

test('current line points alone own focus, tips and clicks even over the earlier line',()=>{
  const c=chartDom(),opened=[];
  const rows=['2026-01','2026-02','2026-03'].map((month,i)=>(
    {'month(date)':month,value:10+i,_previous:{value:10.01+i},_records:1}));
  const data={...answer,layout:'line',rows,
    date:{from:'2026-01-01',to:'2026-12-31'},compare:{from:'2025-01-01',to_date:'2025-12-31'}};
  const chart=c.ui.viewChart({view:data,result:data,onOpen:r=>opened.push(r)});
  c.main.replaceChildren(chart);
  chart.querySelector('.chart-plot').clientWidth=340;
  chart.chartReady();
  const svg=chart.querySelector('svg'),all=svg.querySelectorAll('g');
  assert.equal(all.length,6);
  for(const g of all.slice(0,3)){
    assert.equal(g.attrs['aria-hidden'],'true');
    assert.equal(g.attrs.tabindex,undefined);
    assert.equal(g.dataset.mark,undefined);
    assert.equal(g.querySelector('circle'),null);
  }
  const current=all.slice(3);
  assert.equal(svg.querySelectorAll('circle').length,4);
  assert.match(current[0].attrs['aria-label'],/2025 · 10.01/);
  svg.getBoundingClientRect=()=>({left:45,top:53});
  chart.getBoundingClientRect=()=>({width:340,height:230,left:45,top:53});
  for(const p of current)p.getBoundingClientRect=()=>({left:100,top:95,bottom:120,width:24});
  for(const k of ['offsetHeight','offsetWidth'])chart.querySelector('.chart-tip')[k]=40;
  const second=current[1].querySelector('circle').attrs;
  const e={clientX:45+Number(second.cx)+14,clientY:53+Number(second.cy)};
  svg.onpointermove(e);
  const guide=svg.querySelectorAll('line').find(n=>n.attrs.class==='chart-guide');
  assert.equal(Number(guide.attrs.x1),Number(second.cx));
  svg.onclick(e);
  assert.equal(opened.length,1);
  assert.equal(opened[0],rows[1]);
});

test('pivot columns follow show and cell details include both visible measures',()=>{
  const c=chartDom(),values={invoices:2,balance:125,_records:2};
  for(const show of [['balance'],['balance','invoices']]){
    const data={...answer,layout:'pivot',group_by:['customer','age'],chart:{columns:'age',show},
      measures:[{name:'invoices',type:'number'},{name:'balance',type:'number'}],
      rows:[{...values,customer:'A',age:'Current'}],totals:[values],
      row_totals:[{...values,customer:'A'}],column_totals:[{...values,age:'Current'}]};
    const card=c.ui.viewChart({view:data,result:data});
    const cells=card.querySelector('tbody').children[0].children;
    assert.equal(cells.length,1+2*show.length);
    assert.equal(cells[1].textContent,'125');
    if(show.length===2)assert.equal(cells[3].textContent,'2');
    const detail=cells[1].children[0].attrs['aria-label'];
    assert.match(detail,/Invoices · 2/);
    assert.match(detail,/Balance · 125/);
  }
});

test('the action belongs to the card; number, pivot and their extra visible measures are text',()=>{
  const c=chartDom(),measure={name:'rate',type:'percent',change:'points'};
  const data={...answer,layout:'number',group_by:[],measures:[measure,{name:'won'},{name:'n'}],
    rows:[{rate:35.71,won:5,n:14,_change:{rate:-28.58},_previous:{rate:64.29}}],
    chart:{show:['rate'],better:'up'}};
  const card=c.ui.viewChart({view:data,result:data});
  assert.equal(card.actions.length,0);
  assert.match(card.textContent,/35.7%↓ 28.6 points from 64.3%Won 5 · N 14/);
  assert.doesNotMatch(card.textContent,/Show as table/);
  const trend=card.querySelector('.field-hint').children[0];
  assert.equal(trend.textContent,'↓ 28.6 points');
  assert.equal(trend.dataset.good,'false');
  assert.match(card.querySelector('.chart-amount').parentElement.attrs['aria-label'],/35.71%.*28.58 points from 64.29%/);
  const plot=c.ui.viewChart({view:answer,result:answer});
  assert.equal(plot.actions.length,1);
  assert.equal(plot.querySelector('.chart-switch'),null);
  const pivot=c.chartGallery().find(el=>el.querySelector('.card-title')?.textContent==='Pivot');
  assert.ok(pivot.querySelector('table'));
  assert.equal(pivot.querySelector('.chart-switch'),null);
});

test('row currency precedes the returned literal; the caption and header use the same chart',()=>{
  const c=chartDom();
  const m={name:'value',currency_field:'code',currency:'USD',type:'money'};
  const data={...answer,measures:[m],chart:{show:['value']}};
  const card=c.ui.viewChart({view:{...answer,caption:'This month'},result:data});
  assert.equal(card.querySelector('.chart-note').textContent,'USD · This month');
  const number={...data,layout:'number',group_by:[],rows:[{code:'EUR',value:20}]};
  assert.equal(c.ui.viewChart({view:number,result:number}).querySelector('.chart-amount').textContent,'EUR 20');
  delete number.rows[0].code;
  assert.equal(c.ui.viewChart({view:number,result:number}).querySelector('.chart-amount').textContent,'USD 20');
});


test('tooltip and accessible name include each visible group once and use table labels',()=>{
  const c=chartDom();
  const data={...answer,group_by:['customer'],chart:{show:['value']},
    measures:[...answer.measures,{name:'invoices'}],
    rows:[{customer:'customer-2',customer_label:'Sample Trading',value:32784,invoices:12,_records:12}]};
  const host=c.ui.viewChart({view:data,result:data});
  c.main.replaceChildren(host);
  const plot=host.querySelector('.chart-plot');
  plot.clientWidth=978;host.chartReady();
  const svg=plot.querySelector('svg');
  const description=svg.querySelector('g').attrs['aria-label'];
  assert.equal(description.split('Sample Trading').length,2);
  assert.match(description,/Invoices · 12/);
  assert.doesNotMatch(description,/internal/);
  const texts=svg.querySelectorAll('text').map(el=>el.textContent);
  assert.ok(texts.includes('Sample Trading'));
  assert.ok(texts.includes('32,784'));
});

test('the renderer leaves a lane per column and omits every grouped value label',()=>{
  const c=chartDom(),axis='day(date)';
  for(const [width,n,groups]of [[300,90,1],[978,90,1],[340,4,3]]){
    const rows=Array.from({length:n*groups},(_,i)=>({
      [axis]:new Date(Date.UTC(2026,1,Math.floor(i/groups)+1)).toISOString().slice(0,10),
      status:'g'+i%groups,value:10+i%4,_records:1}));
    const data={...answer,rows,group_by:groups===1?[axis]:[axis,'status']};
    const host=c.ui.viewChart({view:data,result:data});
    c.main.replaceChildren(host);
    host.querySelector('.chart-plot').clientWidth=width;
    host.chartReady();
    const svg=host.querySelector('svg');
    // Marks are painted by series; compare their geometric order.
    const targets=svg.querySelectorAll('rect').filter(r=>r.attrs.class==='chart-hit')
      .sort((a,b)=>Number(a.attrs.x)-Number(b.attrs.x));
    assert.equal(targets.length,rows.length);
    for(let i=1;i<targets.length;i++){
      const a=targets[i-1].attrs,b=targets[i].attrs;
      assert.ok(Number(a.x)+Number(a.width)<=Number(b.x)+1e-7);
    }
    for(const node of svg.querySelectorAll('text')){
      assert.doesNotMatch(node.textContent,/…/);
      assert.notEqual(node.attrs.class,'chart-value');
    }
  }
});


test('groups leave at least a bar between them and split the inner gaps',()=>{
  for(const width of [300,900])for(const count of [2,3,6])for(const side of [false,true]){
    const slot=width/4,lanes=pure.chartBarGroup(slot,count,24,2);
    const axis=side?'y':'x',size=side?'height':'width';
    const bars=Array.from({length:4*count},(_,i)=>{
      const lane=lanes[i%count],centre=(Math.floor(i/count)+.5)*slot;
      return pure.chartBarBox(centre+lane.offset,lane,0,80,44,2,false,side);
    });
    for(const [i,{fill,hit}] of bars.entries()){
      const mid=fill[axis]+fill[size]/2;
      assert.deepEqual(bars.filter(b=>mid>=b.hit[axis]&&mid<b.hit[axis]+b.hit[size]),[bars[i]]);
      if(i%count===0){
        const last=bars[i+count-1].fill;
        assert.ok(Math.abs((fill[axis]+last[axis]+last[size])/2-(i/count+.5)*slot)<1e-7);
      }
      if(!i)continue;
      const prev=bars[i-1],edge=prev.fill[axis]+prev.fill[size];
      const gap=fill[axis]-edge;
      assert.ok(prev.hit[axis]+prev.hit[size]<=hit[axis]+1e-7);
      if(i%count===0){
        assert.ok(gap>2&&gap>=fill[size]-1e-7);
      }else{
        assert.ok(Math.abs(gap-2)<1e-7);
        assert.ok(prev.hit[axis]+prev.hit[size]<=edge+gap/2+1e-7);
        assert.ok(hit[axis]>=edge+gap/2-1e-7);
      }
    }
  }
});

const dashboard=vm.createContext({URLSearchParams,locale:'en-GB',uiText:pure.uiText});
vm.runInContext(section('// calendar-helpers:start','// calendar-helpers:end')+'\n'+helpers+'\nglobalThis.periodNames=dashboardPeriods',dashboard);

test('dashboard links keep each preset relative and send only declared filters',()=>{
  const names=['customer','paid','person','status'];
  const base='#/Dashboard/sample';
  const filters='customer=c%2B1&paid=false&person=a+b&status=Open';
  assert.deepEqual(Array.from(dashboard.periodNames),['today','this_week','last_week','this_month','last_month','this_quarter','last_quarter','this_year','last_year',
    'last_7_days','last_30_days','last_90_days','last_12_months','all']);
  for(const period of dashboard.periodNames){
    const q=dashboard.dashboardQuery(new URLSearchParams('period='+period+'&from=2026-01-01&'+filters+'&unknown=1'),names);
    assert.equal(dashboard.dashboardAddress(base,q,false),base+'?period='+period+'&'+filters);
    assert.ok(dashboard.chartPeriod(period));
  }
  for(const dates of ['from=2026-01-01','to=2026-02-01','from=2026-01-01&to=2026-02-01']){
    const q=dashboard.dashboardQuery(new URLSearchParams(dates+'&'+filters),names);
    assert.equal(dashboard.dashboardAddress(base,q,true),base+'?'+dates+'&'+filters);
  }
  const empty=dashboard.dashboardQuery(new URLSearchParams('period=custom&paid='),names);
  assert.equal(empty.size,0);
  assert.equal(dashboard.dashboardAddress(base,empty,false),base);
  assert.equal(dashboard.dashboardAddress(base,empty,true),base+'?period=custom');
});

test('dashboard comparison uses the answered cutoff, month and year boundaries',()=>{
  const date={from:'2026-12-01',to:'2026-12-31',compared_to:'2026-12-26'};
  const compare={from:'2026-11-01',to_date:'2026-11-26'};
  const result={date,compare};
  assert.equal(dashboard.dashboardRange(result),'1–26 Dec 2026, compared with 1–26 Nov');
  assert.equal(dashboard.dashboardRange({date:{...date,compared_to:null}}),'1–31 Dec 2026');
  assert.equal(dashboard.dashboardRange({date:{from:'2025-12-25',to:'2026-01-03'},compare:{from:'2025-12-15',to_date:'2025-12-24'}}),
    '25 Dec 2025–3 Jan 2026, compared with 15–24 Dec 2025');
  assert.equal(dashboard.dashboardRanges([{result},{result},{error:{}}]),dashboard.dashboardRange(result));
  assert.equal(dashboard.dashboardRanges([{result},{result:{date,compare:{...compare,to_date:'2026-11-25'}}}]),'');
  assert.equal(dashboard.dashboardRange({date:null}),'');
});

test('only tiles comparing the page period contribute to the shared range',()=>{
  const date={period:'this_month',from:'2026-12-01',to:'2026-12-31',compared_to:'2026-12-26'};
  const compare={from:'2026-11-01',to_date:'2026-11-26'};
  const page={layout:'number',result:{layout:'number',date,compare}};
  const fixed={not_filtered_by:['date'],result:{date:{...date,period:'last_12_months'},
    compare:{from:'2025-12-01',to_date:'2025-12-26'}}};
  const next={result:{date,compare:{from:'2025-12-01',to_date:'2025-12-26'}}};
  assert.equal(dashboard.dashboardRanges([fixed,page,{error:{}}]),dashboard.dashboardRange(page.result));
  assert.equal(dashboard.dashboardRanges([fixed,{result:{date}}]),null);
  assert.equal(dashboard.dashboardRanges([fixed,page,next]),'');
  assert.equal(dashboard.dashboardCaption(page,{},new Map(),true),dashboard.dashboardRange(page.result));
  assert.equal(dashboard.dashboardCaption(fixed,{},new Map(),true),'Last 12 months');
});

test('tile notes name their own period and only skipped filters in use',()=>{
  const labels=new Map([['customer','Customer'],['paid','Paid'],['tax','VAT'],['code','Client ID'],['link','eInvoice']]);
  const tile={result:{date:{period:'last_12_months'},description:'Invoices'},not_filtered_by:['date','customer','paid','hidden']};
  assert.equal(dashboard.dashboardCaption(tile,{customer:'c',hidden:true},labels,false),
    'Invoices · Last 12 months · Not filtered by customer');
  assert.equal(dashboard.dashboardCaption({...tile,result:{...tile.result,date:null}},{paid:false},labels,false),'Invoices · Any period · Not filtered by paid');
  assert.equal(dashboard.dashboardCaption({...tile,result:{date:{period:'last_month'}}},{},labels,false),'Last month');
  assert.equal(dashboard.dashboardCaption({result:{description:'Invoices',date:{period:'this_year'}}},{},labels,false),'Invoices');
  const ignored={result:{date:{period:'this_month'}},not_filtered_by:['tax','code','link']};
  assert.equal(dashboard.dashboardCaption(ignored,{tax:1,code:1,link:1},labels,false),
    'This month · Not filtered by VAT · Not filtered by Client ID · Not filtered by eInvoice');
});

test('page numbers omit the repeated period, and custom dates leave just the currency',()=>{
  const caption=r=>dashboard.dashboardCaption({result:r},{},new Map(),false);
  const period={period:'this_month',from:'2026-02-01',to:'2026-02-28'};
  const dates={from:period.from,to:period.to};
  assert.equal(caption({layout:'number',date:period}),'');
  assert.equal(caption({layout:'number',date:period,description:'Unpaid'}),'Unpaid');
  assert.equal(caption({layout:'bar',date:period}),'This month');
  assert.equal(caption({layout:'bar',date:dates}),'');

  const c=chartDom(),state={tileKey:'monthly'};
  const m={name:'value',currency:'USD',type:'money'};
  const chart={show:['value']},result={...answer,measures:[m],chart,date:dates};
  const host=c.ui.viewChart({view:{...result,caption:caption(result)},result,state});
  assert.equal(host.querySelector('.chart-note').textContent,'USD');
  for(const [date,description,note] of [
    [{period:'last_12_months',...dates},'Compared with the year before','Last 12 months'],
    [null,'Unpaid invoices by days overdue','Any period']
  ]){
    const tile={not_filtered_by:['date'],result:{...result,date,description,compare:{from:'2025-02-01',to_date:'2025-02-28'}}};
    const caption=dashboard.dashboardCaption(tile,{},new Map(),true);
    const chart=c.ui.viewChart({view:{...tile.result,caption},result:tile.result,state});
    assert.equal(chart.querySelector('.chart-note').textContent,'USD · '+description+' · '+note);
  }
  const number={...result,layout:'number',description:'Unpaid',group_by:[],rows:[{value:20,_change:{value:15}}]};
  const card=c.ui.viewChart({view:{...number,caption:caption(number)},result:number,state});
  assert.match(card.textContent,/20.*15%.*Unpaid/);
  assert.equal(card.children.indexOf(card.querySelector('.chart-note')),2);
});

test('the group count only explains missing rows without an Other entry',()=>{
  const cut={rows:[{stage:'Paid'},{stage:'New'}],groups_total:5,truncated:true};
  assert.equal(dashboard.dashboardTruncated(cut),true);
  assert.equal(dashboard.dashboardTruncated({...cut,layout:'pivot'}),true);
  assert.equal(dashboard.dashboardTruncated({...cut,truncated:false}),false);
  assert.equal(dashboard.dashboardTruncated({...cut,groups_total:2}),false);
  const rows=[...cut.rows,{_other:true,_other_by:{stage:3}}];
  for(const groups_total of [3,5])assert.equal(dashboard.dashboardTruncated({...cut,rows,groups_total}),false);
});

test('widths follow catalogue order and pair only consecutive phone numbers',()=>{
  const tiles=['number','number','number','bar','line','pivot','number'].map((layout,i)=>({layout,width:[1,1,1,3,2,4,1][i]}));
  for(const width of [320,390,768])assert.deepEqual([...dashboard.dashboardWidths(tiles,width)],[1,1,2,2,2,2,2]);
  for(const width of [769,820,1100])assert.deepEqual([...dashboard.dashboardWidths(tiles,width)],[1,1,2,2,2,2,2]);
  for(const width of [1101,1280])assert.deepEqual([...dashboard.dashboardWidths(tiles,width)],[1,1,1,3,2,4,1]);
  const mixed=[{width:3},{width:1},{width:4},{width:2},{width:1},{width:1},{width:1}];
  assert.deepEqual([...dashboard.dashboardWidths(mixed,820)],[2,2,2,2,1,1,2]);
  assert.deepEqual([...dashboard.dashboardWidths([{layout:'number'},{layout:'donut',width:1}],820)],[1,1]);
  assert.deepEqual([...dashboard.dashboardWidths([{layout:'number'}],1101)],[1]);
  assert.deepEqual([...dashboard.dashboardWidths([],390)],[]);
});

test('tile drill uses the returned dates, all time and applied filters',()=>{
  const result={group_by:['stage'],date:{from:'2026-02-01',to:'2026-02-28',compared_to:'2026-02-03'},filters_applied:{paid:false,customer:'c+1'}};
  const row={stage:'Open',_records:1};
  assert.deepEqual(Object.fromEntries(pure.chartDrill(result,row)),{'group.stage':'"Open"',from:'2026-02-01',to:'2026-02-28',paid:'false',customer:'c+1'});
  assert.equal(pure.chartDrill({...result,date:{field:'day',from:null,to:null}},row).get('period'),'all');
  assert.equal(pure.chartDrill({...result,date:null},row).has('period'),false);
});

test('twelve values across two tiles keep shared colours and resolve collisions locally',()=>{
  const shared=new Map(),first=new Map(),second=new Map();
  const colour=(tile,k)=>pure.chartPalette(shared,tile,k,[]);
  for(const k of 'ABCDEFGH')colour(first,k);
  for(const k of 'AIJKLB')colour(second,k);
  assert.equal(shared.size,12);
  assert.equal(shared.get('A'),shared.get('I'));
  assert.equal(new Set(second.values()).size,6);
  assert.equal(colour(first,'A'),colour(second,'A'));
  assert.equal(colour(second,'I'),2);
  assert.equal(colour(second,'I'),2);
});

test('only visible dated tiles without a fixed period follow the board',()=>{
  const views=new Map([['sales',{date:'date'}],['pipeline',{}]]);
  const follows=tiles=>dashboard.dashboardHasPeriod(tiles,views);
  assert.equal(follows([{view:'pipeline'}]),false);
  assert.equal(follows([{view:'sales',period:'last_year'}]),false);
  assert.equal(follows([{view:'sales',not_filtered_by:['date']}]),false);
  assert.equal(follows([{view:'pipeline'},{view:'sales'}]),true);
});

test('linked dashboard filters restore permitted labels, fall back to the ID, and browse on click',async()=>{
  const c=chartDom(),urls=[];
  Object.assign(c,{
    labs:{},refMore:{},refLabels:{},clearTimeout,refLoads:{},
    recordPath:(entity,id)=>'/records/'+entity+'/'+encodeURIComponent(id),
    api:async(method,url)=>{
      urls.push(url);
      if(url.includes('/hidden?'))throw Error('Not found');
      return {_labels:{Customer:{'c+1':'Sample Trading'}},items:[{id:'c+1'}]};
    }
  });
  vm.runInContext([section('ui.refPicker=function refInput(', '// mcp-shared:end'),
    section('function filterControl(', 'const refLoads='),
    section('function dashboardFilter(', 'async function dashboardPage('),
  ].join('\n'),c);
  const pick=value=>c.dashboardFilter('customer',{field:{type:'ref',entity:'Customer'},label:'Customer'},value,()=>{});
  const linked=pick('c+1'),missing=pick('hidden');
  await new Promise(setImmediate);
  assert.ok(linked.querySelector('.ref-picker-inline'));
  assert.ok(linked.querySelector('.ref-browse'));
  assert.ok(linked.querySelector('.ref-clear'));
  const input=linked.querySelector('input');
  assert.equal(input.value,'Sample Trading');
  assert.equal(input.placeholder||input.attrs.placeholder,'All');
  assert.equal(missing.querySelector('input').value,'hidden');
  assert.equal(urls.length,2);
  input.click();
  await new Promise(setImmediate);
  assert.equal(linked.querySelector('.ref-option').textContent,'Sample Trading');
  assert.equal(urls.length,3);
  assert.match(urls[2],/q=&/);
});

test('dashboard user filters show the account label and search by name or ID',async()=>{
  const c=chartDom(),changes=[];
  Object.assign(c,{
    clearTimeout,people:null,meta:{employee_names:{helper:{display_name:'Riley',title:'Support'}}},
    api:async(method,url)=>{
      assert.equal(url,'/people');
      return {items:[{name:'helper'},{name:'another'}]};
    }
  });
  vm.runInContext([section('ui.refPicker=function refInput(', '// mcp-shared:end'),
    section('function filterControl(', 'const refLoads='),
    section('let peopleLoad;', 'function lazyOptions('),
    section('function dashboardFilter(', 'async function dashboardPage('),
  ].join('\n'),c);
  const field=c.dashboardFilter('owner',{field:{type:'user'},label:'Owner'},'helper',id=>changes.push(id));
  const input=field.querySelector('input');
  assert.equal(input.value,'Riley · Support');
  input.onclick();
  await new Promise(setImmediate);
  assert.equal(field.querySelector('.ref-option').textContent,'Riley · Support');
  assert.equal((await vm.runInContext("peopleFilter.searchRecords('rile')",c))[0].id,'helper');
  assert.equal((await vm.runInContext("peopleFilter.searchRecords('OTH')",c))[0].id,'another');
  field.querySelector('.ref-option').onclick();
  assert.deepEqual(changes,['helper']);
});

test('dashboard uses one answer, latest request wins, and errors leave the previous figures',async()=>{
  const c=chartDom(),pending=[];
  const board={label:'Sales',name:'sales',tiles:[{view:'monthly'}]};
  const page={active:()=>true};
  const get=(_,url)=>new Promise((resolve,reject)=>pending.push({resolve,reject,url}));
  Object.assign(c,{
    window:{innerWidth:390,addEventListener(){},removeEventListener(){}},
    location:{hash:'#/Dashboard/sales'},history:{replaceState(a,b,url){c.location.hash=url}},
    nav(){},ttl:{},summaryViews:[{name:'monthly',layout:'bar',on:'Deal',date:'date'}],board,
    liveScreen:()=>page,livePageReady:(p,refresh)=>{p.refresh=refresh},
    liveInteraction:()=>false,liveVisible:()=>true,liveEqual:(a,b)=>JSON.stringify(a)===JSON.stringify(b),
    keepView:(_,paint)=>paint(),when:String,api:get,quietGet:url=>get('GET',url),
    Option:class {constructor(label,value){this.textContent=label;this.value=value}}
  });
  vm.runInContext([section('const periodField=', 'async function summariesPage('),
    section('function summaryCards(', '// mcp-shared:end'),
    "let cur,lastHash; const dashboardHref=v=>'#/Dashboard/'+v.name"
  ].join('\n'),c);
  const result=label=>({as_of:'2026-02-03',date:{period:'this_month'},tiles:[
    {label,layout:'bar',width:2,view:'monthly',result:{...answer,filters_applied:{},date:{period:'this_month'}}}
  ]});
  const opened=vm.runInContext('dashboardPage(board,new URLSearchParams())',c);
  assert.equal(pending.length,1);
  assert.equal(pending[0].url,'/views/sales');
  pending[0].resolve(result('First'));
  assert.equal(await opened,true,c.main.textContent);
  const period=c.main.querySelector('select');
  assert.equal(period.value,'this_month');
  for(const name of ['last_month','last_year']){
    period.value=name;period.onchange();
  }
  assert.equal(pending.length,3);
  assert.equal(c.location.hash,'#/Dashboard/sales?period=last_year');
  assert.equal(pending[2].url,'/views/sales?period=last_year');
  pending[2].resolve(result('Latest'));
  pending[1].resolve(result('Obsolete'));
  await new Promise(setImmediate);
  const grid=c.main.querySelector('.dashboard-grid');
  assert.equal(grid.querySelector('.card-title').textContent,'Latest');
  const failed=page.refresh();
  pending[3].reject(Error('Range unavailable'));
  assert.equal(await failed,false);
  assert.match(c.main.textContent,/Range unavailable/);
  assert.equal(grid.querySelector('.card-title').textContent,'Latest');
  const resumed=page.refresh();
  pending[4].resolve({...result('Recovered'),tiles:[...result('Recovered').tiles,
    {view:'missing',label:'Amounts',layout:'number',width:1,error:{message:'Too many records'}}]});
  assert.equal(await resumed,true,c.main.textContent);
  assert.doesNotMatch(c.main.textContent,/Range unavailable/);
  assert.match(grid.textContent,/Recovered.*Too many records.*Try again/);

  for(const fixed of [false,true]){
    board.tiles=[fixed?{view:'monthly',period:'last_year'}:{view:'pipeline'}];
    const openedAgain=vm.runInContext("dashboardPage(board,new URLSearchParams('period=last_month'))",c);
    const request=pending.at(-1);
    assert.equal(request.url,'/views/sales');
    const data=result('Own dates');
    data.tiles[0].view=board.tiles[0].view;
    data.tiles[0].not_filtered_by=['date'];
    if(!fixed)delete data.tiles[0].result.date;
    request.resolve(data);
    assert.equal(await openedAgain,true);
    assert.equal(c.main.querySelector('.dashboard-controls').querySelector('select'),null);
    assert.equal(c.main.querySelector('.card-title').textContent,'Own dates');
  }
});

test('dashboard plots grow and then shrink without feeding back the earlier SVG height',()=>{
  for(const [layout,group] of [['line','month(date)'],['bar','customer']]){
    const c=chartDom();
    const data={...answer,layout,group_by:[group],rows:[{[group]:layout==='line'?'2026-01':'A',value:3,_records:1}]};
    const host=c.ui.viewChart({view:data,result:data,state:{tileKey:'one'}});
    const grid=c.ui.el('div','dashboard-grid',host);
    c.main.replaceChildren(grid);
    const plot=host.querySelector('.chart-plot');
    plot.clientWidth=240;
    for(const h of [230,323,276,230]){
      plot.clientHeight=h;
      host.chartReady();
      const svg=plot.querySelector('svg');
      assert.equal(+svg.attrs.height,h);
      host.chartReady();
      assert.equal(plot.querySelector('svg'),svg);
    }
  }
});

test('Chinese calendar, current and comparison spans lead with the year',()=>{
  const zh=vm.createContext({locale:'zh-CN',uiText:(key,name)=>'，对比'+name});
  vm.runInContext(section('// calendar-helpers:start','// calendar-helpers:end')+'\n'+helpers,zh);
  const date={from:'2026-12-01',to:'2026-12-31',compared_to:'2026-12-26'};
  const compare={from:'2026-11-01',to_date:'2026-11-26'};
  assert.match(zh.calDateSpan(date.from,date.to),/^2026年12月1日.*31日$/);
  assert.match(zh.dashboardRange({date,compare}),/^2026年12月1日.*26日，对比2026年11月1日.*26日$/);
  assert.match(zh.calDateSpan('2025-12-31','2026-01-02'),/^2025年12月31日.*2026年1月2日$/);
});

test('a dashboard number without records stays compact even with a previous period',()=>{
  const c=chartDom();
  const data={...answer,layout:'number',group_by:[],rows:[{value:0,_records:0}],records:0,
    date:{from:'2026-12-01',to:'2026-12-31'},compare:{from:'2026-11-01',to_date:'2026-11-30'}};
  const card=c.ui.viewChart({view:data,result:data,state:{tileKey:'amount'}});
  assert.equal(card.textContent,'Nothing to show yet.');
  assert.equal(card.querySelector('.empty'),null);
  assert.equal(card.querySelector('.chart-number'),null);
  const emptyChart=c.ui.viewChart({view:answer,result:{...answer,rows:[],date:data.date},state:{tileKey:'trend'}});
  assert.ok(emptyChart.querySelector('.empty'));
  assert.match(emptyChart.textContent,/Nothing in this period/);
});

test('visible measure captions come from the localised view, even on a dashboard tile',()=>{
  const c=chartDom();
  c.meta.views={monthly:{measure_labels:{value:'Jumlah',internal:'Rahsia'}}};
  const card=c.ui.viewChart({view:{...answer,name:'monthly'},result:answer,state:{tileKey:'month',table:true}});
  assert.match(card.textContent,/Jumlah/);
  assert.doesNotMatch(card.textContent,/Rahsia/);
});

test('Malay calendar spans keep their existing order and punctuation',()=>{
  const ms=vm.createContext({locale:'ms-MY',uiText:pure.uiText});
  vm.runInContext(section('// calendar-helpers:start','// calendar-helpers:end')+'\n'+helpers,ms);
  const range={from:'2026-12-01',to:'2026-12-31'};
  const end=new Intl.DateTimeFormat('ms-MY',{timeZone:'UTC',day:'numeric',month:'short',year:'numeric'}).format(new Date(range.to));
  assert.equal(ms.calDateSpan(range.from,range.to),'1 – '+end);
  assert.equal(ms.dashboardRange({date:range}),'1–'+end);
});

test('the records behind a summary line can be asked for again after a failed request',async()=>{
  const c=chartDom(),failures=[],ids=Array.from({length:45},(_,i)=>'d'+i);
  const view={name:'stages',label:'Deals by stage',on:'Deal',group_by:['stage']};
  Object.assign(c,{
    labs:{},locale:'en',cardSpec:()=>null,isPhone:()=>true,listFields:()=>['title'],
    summaryRecordFields:()=>'id,title',summaryFieldName:(e,k)=>k,humanEnum:String,ftitle:(e,k)=>k,
    when:String,liveEqual:()=>false,location:{hash:'#/Summaries'},
    api:async(method,url)=>{
      if(url.startsWith('/views/'))return {records:ids};
      if(failures.shift())throw Error('You\u2019re offline: this was not loaded.');
      return {items:new URLSearchParams(url.split('?')[1]).get('id.in').split(',').map(id=>({id,title:'Deal '+id}))};
    }
  });
  vm.runInContext([section('function loadFailed(', '// One record on its own page'),
    section('const periodField=', 'async function summariesPage('),
    section('function summaryCards(', '// mcp-shared:end'),
  ].join('\n'),c);
  c.ui.sheet=({body})=>{
    c.main.replaceChildren(body);
    return {el:body,close(){}};
  };
  const cards=c.summaryCards({active:()=>true,params:()=>new URLSearchParams(),colours:new Map()});
  const summary=cards(view);
  summary.paint({group_by:['stage'],measures:[{name:'deals',of:'count()'}],rows:[{stage:'Open',deals:45,_records:45}],records:45});
  const press=async name=>{
    c.main.querySelectorAll('button').find(b=>b.textContent===name).click();
    await new Promise(setImmediate);
  };
  failures.push(true,true);
  summary.content.querySelector('.list-item').click();
  await new Promise(setImmediate);
  assert.equal(c.main.textContent,'You\u2019re offline: this was not loaded.Try again','nothing still looks as if it were loading');
  assert.equal(c.main.querySelectorAll('.skeleton').length,0);
  await press('Try again');
  assert.equal(c.main.querySelectorAll('button').length,1,'one message, however often it fails');
  await press('Try again');
  assert.match(c.main.textContent,/Deal d0.*Deal d19/);
  assert.doesNotMatch(c.main.textContent,/offline/);
  failures.push(true);
  await press('Next');
  assert.match(c.main.textContent,/Deal d0.*offline.*Try again/,'the page that was shown stays');
  await press('Try again');
  assert.match(c.main.textContent,/Deal d20.*Deal d39/);
  assert.doesNotMatch(c.main.textContent,/offline|Deal d0/);
});
