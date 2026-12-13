const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');

const html = fs.readFileSync(`${__dirname}/index.html`, 'utf8');
const source = html.split('// screen-split:start\n')[1].split('\n// screen-split:end')[0];
const split = vm.runInNewContext(`${source}\nsplitScreenTime`);

function check(start, end, calls, expected){
  const result = split(start, end, calls);
  assert.deepEqual({...result}, expected);
  assert.equal(result.network + result.server + result.drawing, result.total);
}

test('overlapping calls count once and each app duration is capped at the call length', ()=>{
  check(100, 220, [
    {start:130,end:180,timing:'app;dur=15.0'},
    {start:155,end:160,timing:'app;dur=50.0'},
    {start:110,end:155,timing:'proxy;dur=5, app;dur=30.0'},
    {start:190,end:200,timing:'app;dur=5.0'},
  ], {total:120,network:40,server:40,drawing:40});
});

test('missing timing contributes network and calls outside the opening are ignored', ()=>{
  check(10, 100, [
    {start:0,end:30,timing:'app;dur=10.0'},
    {start:20,end:40,timing:'app;dur=10.0'},
    {start:30,end:50,timing:''},
    {start:90,end:110,timing:'app;dur=10.0'},
  ], {total:90,network:22.5,server:7.5,drawing:60});
  check(0, 100, [{start:10,end:55,timing:'cache;dur=1.2'}], {total:100,network:45,server:0,drawing:55});
});

test('a screen with no calls spends all its time drawing', ()=>{
  check(0, 38, [], {total:38,network:0,server:0,drawing:38});
});

test('only completed, visible openings enter the silent keepalive batch', ()=>{
  const collection = html.split('const screenTiming=')[1].split('\nconst can=')[0];
  const frames = [], events = new Map(), sent = [];
  const document = {hidden:false,addEventListener:(event,fn)=>events.set(event,fn)};
  const location = {hash:'#/Widget'};
  let now = 0, timer;
  const timing = vm.runInNewContext(`${source}\nconst screenTiming=${collection}\nscreenTiming`, {
    document,location,lastHash:location.hash,overlays:[],A:'/api/v1',
    performance:{now:()=>now,getEntriesByType:()=>[]},
    addEventListener:(event,fn)=>events.set(event,fn),requestAnimationFrame:fn=>frames.push(fn),
    setTimeout(fn,delay){assert.equal(delay,10000);timer=fn},clearTimeout(){timer=null},
    fetch(url,options){sent.push({url,options});return Promise.reject(new Error('offline'))},
  });
  const open = (screen,name,id)=>timing.open(screen,name,id,now,location.hash);
  timing.session(true);
  now=10;
  const boot=timing.start('/meta');
  assert.equal(timing.start('/live?since=1'),undefined);
  now=30;
  timing.end(boot,{headers:{get:()=> 'app;dur=12.0'}});
  const list=open('list','Widget');
  timing.drawn(list,true);
  now=48;
  frames.shift()();
  assert.equal(timer,undefined);
  now=64;
  frames.shift()();
  assert.equal(open('list','Widget'),undefined);
  const missed=open('record','Widget','first');
  const hidden=open('record','Widget','second');
  timing.drawn(missed,true);
  timing.drawn(hidden,true);
  document.hidden=true;
  events.get('visibilitychange')();
  document.hidden=false;
  while(frames.length)frames.shift()();
  events.get('pagehide')();
  assert.equal(sent.length,1);
  assert.equal(sent[0].url,'/api/v1/performance/screens');
  assert.equal(sent[0].options.keepalive,true);
  assert.deepEqual(JSON.parse(sent[0].options.body),{
    screens:[{screen:'list',name:'Widget',total:64,network:8,server:12,drawing:44}],
  });
  assert.equal(timer,null);
  const failed=open('page','Backups');
  timing.drawn(failed,false);
  assert.equal(frames.length,0);
  const signedOut=open('page','Settings');
  timing.drawn(signedOut,true);
  timing.session(false);
  while(frames.length)frames.shift()();
  events.get('pagehide')();
  assert.equal(sent.length,1);
});
