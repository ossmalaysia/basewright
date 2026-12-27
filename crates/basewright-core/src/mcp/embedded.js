function viewArgs(name,params){
  const group=Object.create(null),filters=Object.create(null),args={name,group};
  for(const [k,v] of params){
    if(k.startsWith('group.'))group[k.slice(6)]=JSON.parse(v);
    else if(['from','to','period'].includes(k))args[k]=v;
    else filters[k]=v;
  }
  if(Object.keys(filters).length)args.filters=filters;
  return args;
}
// The host owns authentication and transport. Only the theme is saved on
// the signed-in account. Navigation and other preferences stay in this frame.
function mountWorkspace(request, capabilities, decode, hostContext) {
  const embedded=true, locked=false, ls=new Map();
  const byId=id=>document.getElementById(id), main=byId('main'), ttl=byId('ttl');
  const screenTiming={open(){},skip(){},drawn(){},cancel(){}};
  const history={replaceState(_state,_title,h){hash=h}};
  let hash='', active=false, trail=[], generation=0;
  const location={get hash(){return hash},set hash(h){void navigateTo(h)}};
  /*thin-components*/
  /*chat-controls*/

  const PAGES={Summaries:summariesPage,Approvals:()=>approvalsPage(),
    Files:filesPage,Downloads:downloadsPage,Notifications:notificationsPage};
  const quietGet=path=>api('GET',path);
  const fieldName=(e,k)=>ftitle(e,k), jobTime=at=>new Date(at).toLocaleTimeString();

  function syncNotices(){paintCount()}
  function refresh(){return start(hash)}
  const invoke=(name,args)=>request('tools/call',{name,arguments:args});
  async function toolData(name,args){
    const r=await invoke(name,args);
    if(r.isError){
      const msg=r.content?.[0]?.text;
      let err;
      try{err=JSON.parse(msg)}catch{}
      throw Object.assign(Error(err?.message||msg||'Request failed'),{err,status:err?.code==='not_found'?404:err?.code==='forbidden'?403:400});
    }
    return r._meta?.basewrightData??decode(r);
  }
  function api(method,path,body={}){
    if(method==='GET')return toolData('workspace_read',{path});
    listCounts.clear();
    return write(method,path,body).finally(()=>listCounts.clear());
  }
  function write(method,path,body){
    if(path==='/batch')return toolData('batch_records',body);
    if(path.startsWith('/records/')){
      const [,,entity,id,op]=path.split('/').map(decodeURIComponent);
      if(op==='merge')return toolData(body.confirm_token?'merge_records':'preview_merge',{entity,keep:id,...body});
      if(method==='DELETE')return toolData('delete_record',{entity,id,confirm:true,version:body.version});
      if(method==='PATCH')return toolData('update_record',{entity,id,data:body});
      if(!id&&method==='POST')return toolData('create_record',{entity,data:body});
    }
    if(method==='POST')return toolData('workspace_action',{path,body});
    throw Error('This operation is unavailable in chat.');
  }

  function preference(name,options,value,change){
    const el=ui.select({options,value}).control;
    el.setAttribute('aria-label',uiText(name));
    el.onchange=async()=>{const v=el.value;el.value=value;if(await leaveOk()){dirty=false;change(v)}};
    return el;
  }
  function resize(){
    const dims=hostContext.containerDimensions||{};
    const height=dims.height||Math.min(dims.maxHeight||640,640);
    if(height>0)root.style.setProperty('--app-height',height+'px');
  }
  async function displayMode(){
    try{
      const mode=hostContext.displayMode==='fullscreen'?'inline':'fullscreen';
      const result=await request('ui/request-display-mode',{mode});
      hostContext.displayMode=result.mode;nav();
    }catch(e){ui.toast(e.message,{tone:'danger'})}
  }
  let savingTheme=false;
  function themeMenu(){
    const trigger=ui.iconButton({label:'Theme',icon:root.dataset.theme==='dark'?'sun':'moon'});
    trigger.disabled=savingTheme;
    const items=[['host','Follow chat'],['light','Light'],['dark','Dark']].map(([key,label])=>({
      label:uiText(label),disabled:key===themeChoice,
      onClick:async()=>{
        if(savingTheme)return;
        applyTheme(key);
        savingTheme=true;nav();
        try{
          if(me.is_user)await toolData('workspace_theme',{theme:key});
          else ui.toast(uiText('Theme changed in this panel only.'));
        }catch{ui.toast(uiText('Theme changed in this panel only.'),{tone:'warning'})}
        finally{savingTheme=false;if(active)nav()}
      }
    }));
    return ui.menu({trigger,items});
  }
  function nav(){
    const side=byId('side'), scroll=side.scrollTop;
    const collapse=ui.iconButton({label:uiText(root.classList.contains('rail')?'Expand menu':'Collapse menu'),
      icon:root.classList.contains('rail')?'expand':'collapse',onClick:()=>{
        ls.set('basewright.menu',root.classList.toggle('rail')?'rail':'full');nav()
      }});
    collapse.classList.add('nav-collapse');
    side.replaceChildren(ui.el('h1','',[ui.el('span','',meta.app?.title||meta.app?.name||'Basewright'),collapse]));
    workspaceNavigation(side);
    side.scrollTop=scroll;
    const destinations=[['#/Summaries/overview',uiText('Overview')],...Object.keys(meta.entities).map(e=>['#/'+e,etitle(e)]),
      ...dashboardViews.map(v=>[dashboardHref(v),v.label||v.name]),
      ...calendarViews.map(v=>[calHref(v),v.label||v.name]),
      ...Object.keys(PAGES).filter(k=>(k!=='Downloads'||canSeeDownloads())&&(k!=='Summaries'||summaryViews.length)).map(k=>['#/'+k,uiText(k)])];
    const h=hash.split('?')[0], chosen=destinations.find(([url])=>url===h)?.[0]||'#/'+cur;
    const pick=preference('Workspace',destinations,chosen,h=>go(h));
    pick.id='destination';
    const lang=preference('Language',languages,language,k=>{
      language=root.lang=k;locale=k==='ms'?'ms-MY':k==='en'?undefined:k;void start(hash)
    });
    const command=(label,icon,onClick)=>ui.iconButton({label:uiText(label),icon,onClick});
    const more=ui.el('div','commands',[
      chat.button(),
      command('Search','search',palette),
      command('Refresh','refresh',async()=>{if(await leaveOk())await refresh()}),
      themeMenu(),
      lang,
      hostContext.availableDisplayModes?.includes('fullscreen')?command(hostContext.displayMode==='fullscreen'?'Exit full screen':'Full screen',hostContext.displayMode==='fullscreen'?'collapse':'expand',displayMode):null,
      command('Close','close',close)
    ]);
    byId('bar').replaceChildren(command('Back','chevron-left',async()=>{
      if(!trail.length)return close();
      if(await leaveOk()){dirty=false;void navigateTo(trail.pop(),false)}
    }),pick,more);
  }
  let layout;
  function styles(){
    const on=active||!!layout;
    byId('compact').media=on?'not all':'all';
    byId('thin').media=on?'all':'not all';
    root.toggleAttribute('data-embedded',on);
  }
  function enable(on){
    active=on;live=on;
    byId('answer').hidden=on;
    byId('app-shell').hidden=!on;
    styles();
    if(!on)layout?.();
  }
  function plain(){
    if(layout)window.removeEventListener('resize',layout);
    layout=null;styles();
  }
  async function charts(next,area,current){
    if(active)return;
    const token=generation;
    if(!meta)await reloadMeta();
    if(active||token!==generation||!current())return;
    const {data,args}=next,board=meta.views?.[args.name],colours=new Map();
    const tiles=data.tiles||[{view:args.name,label:data.label,layout:data.layout,width:4,result:data}];
    const grid=ui.el('div','dashboard-grid');
    const labels=new Map(Object.keys(data.filters_applied||{}).map(k=>[k,human(k)]));
    const onDrill=(v,row,p)=>{if(p&&grid.isConnected&&!active)navigate('run_view',viewArgs(v.name,p))};
    const cardFor=summaryCards({colours,onDrill});
    const occurrences=new Map();
    tiles.forEach(t=>{
      const r=t.result,definition=meta.views?.[t.view];
      const label=board?.tiles?.find(x=>x.view===t.view)?.label||t.label;
      if(t.error){
        const message=ui.el('strong','',uiText('This tile could not be loaded'));
        grid.append(ui.card({title:label,body:[message,ui.el('p','field-hint',t.error.message)]}));
        return;
      }
      const caption=data.tiles?dashboardCaption(t,data.filters_applied,labels,true,definition?.description)
        :summaryCaption(definition?.description??data.description,[]);
      const v={...r,name:t.view,label:data.tiles?label:definition?.label||label,caption};
      const occurrence=occurrences.get(t.view)||0;
      occurrences.set(t.view,occurrence+1);
      const {card,paint}=cardFor(v,t,data.tiles?{colours,tileKey:JSON.stringify([t.view,occurrence])}:{colours});
      paint(r);
      if(!data.tiles){
        card.querySelector('.card-title').hidden=true;
        card.style.gridColumn='1 / -1';
      }
      grid.append(card);
    });
    layout=()=>{
      if(active)return;
      dashboardGrid(grid,tiles);
      for(const chart of grid.querySelectorAll('.view-chart'))chart.chartReady();
    };
    try{
      resize();styles();
      area.replaceWith(grid);layout();
      if(!data.tiles){
        const title=byId('view').querySelector('h1');
        if(board?.label)title.textContent=board.label;
        byId('view').querySelector('.report-description')?.remove();
      }
      window.addEventListener('resize',layout);
    }catch{
      grid.replaceWith(area);plain();
    }
  }
  async function close(){
    if(!await leaveOk())return;
    chat.stop();generation++;dirty=false;liveScreen();hash='';trail=[];
    main.replaceChildren();enable(false);
  }
  async function navigateTo(h,push=true){
    if(!active||!h.startsWith('#/')||!await leaveOk())return;
    dirty=false;
    if(push&&hash&&h!==hash)trail.push(hash);
    hash=h;main.scrollTop=0;
    try{
      const shown=await route();
      chat.changed();
      return shown!==false;
    }catch(e){failure(e);return false}
  }
  function failure(e){
    main.replaceChildren(ui.banner({tone:'danger',text:e.message}),ui.button({label:'Back',onClick:close}));
  }
  async function reloadMeta(){
    const identity=needsTheme ? '/whoami?theme=1' : '/whoami';
    [meta,me]=await Promise.all([api('GET','/meta?lang='+language),api('GET',identity)]);
    if(needsTheme && me.mcp_theme)applyTheme(me.mcp_theme);
    needsTheme=false;
    applyDesign(meta.appearance?.design);
  }
  async function start(destination){
    const token=++generation;
    dirty=false;
    liveScreen();
    main.replaceChildren(ui.skeleton({kind:'rows'}));
    try{
      const [,views]=await Promise.all([reloadMeta(),api('GET','/views')]);
      if(token!==generation)return;
      labs={};refs={};refMore={};people=null;calZones.clear();
      for(const v of views.items)v.label=meta.views?.[v.name]?.label||v.label;
      summaryViews=views.items.filter(isSummaryView);
      dashboardViews=views.items.filter(v=>v.layout==='dashboard');
      calendarViews=views.items.filter(v=>v.layout==='calendar');
      const h=typeof destination==='function'?destination():destination;
      return await navigateTo(h,false);
    }catch(e){if(token===generation)failure(e)}
  }
  async function open(next){
    if(active&&!await leaveOk())return;
    resize();enable(true);trail=[];
    const args=next.args, page=next.name==='open_workspace'?args.page:({
      my_pending_approvals:'approvals',run_view:next.data.layout==='calendar'?'calendar':'summaries'
    })[next.name];
    return start(()=>{
      const entity=args.entity||firstEntity();
      if(args.layout&&entity)layouts.set(entity,args.layout);
      if(page==='overview'||(!page&&!args.entity&&next.name==='open_workspace'))return '#/Summaries/overview';
      if(next.name==='run_view'&&next.data.layout==='dashboard'){
        const board=dashboardViews.find(v=>v.name===args.name);
        if(board){
          const q=new URLSearchParams({...args.filters,period:args.period||'',from:args.from||'',to:args.to||''});
          return dashboardAddress(dashboardHref(board),dashboardQuery(q,board.filters||[]),false)
        }
      }
      if(page==='dashboard'){
        const name=args.view||dashboardViews[0]?.name;
        return name?dashboardHref({name}):'#/Dashboard';
      }
      if(page==='calendar'&&calendarViews.length){
        const view=calendarViews.find(v=>v.name===(args.view||args.name))||calendarViews[0];
        return calHref(view)+'?at='+encodeURIComponent(args.at||args.from||'');
      }
      const target=Object.keys(PAGES).find(p=>p.toLowerCase()===page);
      if(target)return '#/'+target;
      if(!entity)return '#/Summaries/overview';
      return '#/'+encodeURIComponent(entity)+(page==='new'?'/new':args.id?'/'+encodeURIComponent(args.id):args.q?'?q='+encodeURIComponent(args.q):'');
    });
  }

  // An MCP iframe has no browser history and commonly disallows native form
  // submission. Dispatch to the shared handlers without leaving the frame.
  document.addEventListener('click',e=>{
    if(!active)return;
    const submit=e.target.closest('button[type=submit]');
    if(submit?.form?.onsubmit&&!submit.disabled){
      e.preventDefault();submit.form.dispatchEvent(new Event('submit',{cancelable:true}));return;
    }
    const link=e.target.closest('a[href]');
    if(!link)return;
    const href=link.getAttribute('href');
    if(href.startsWith(A+'/files/')||href.startsWith(A+'/documents/')){
      e.preventDefault();e.stopPropagation();void viewDoc(href,link.textContent,null,link.hasAttribute('download')&&!href.startsWith(A+'/files/'));
    }else if(!href.startsWith('#/')){
      e.preventDefault();
      if(/^https?:\/\//i.test(href)&&capabilities().openLinks)request('ui/open-link',{url:href}).catch(e=>ui.toast(e.message));
      else ui.toast('Open this link in Basewright.');
    }
  },true);
  document.addEventListener('click',e=>{
    const a=e.target.closest('a[href^="#/"]');
    if(active&&a&&!e.defaultPrevented){
      e.preventDefault();a.closest('.toast')?.remove();go(a.getAttribute('href'));
    }
  });
  document.addEventListener('keydown',e=>{
    if(!active||e.defaultPrevented||e.key!=='Enter'||e.isComposing||!e.target.matches('input:not([role=combobox])'))return;
    const submit=e.target.form?.querySelector('button[type=submit]:enabled');
    if(submit){e.preventDefault();submit.click()}
  });
  mq.addEventListener('change',()=>{if(active&&meta&&!dirty&&!onDashboard()&&!overlays.length)route()});
  function encodeFile(file){
    return new Promise((resolve,reject)=>{
      const reader=new FileReader();
      reader.onerror=()=>reject(reader.error);
      reader.onload=()=>resolve(reader.result.split(',')[1]);
      reader.readAsDataURL(file);
    });
  }
  async function upload(file){
    return toolData('upload_file',{name:file.name,mime:file.type||'application/octet-stream',content_base64:await encodeFile(file)});
  }
  async function downloadExport({filename,mime,encoding,content}){
    if(typeof content!=='string')throw Error('File unavailable. Refresh and try again.');
    if(!capabilities().downloadFile)throw Error('This host does not support saving files. Use Downloads or Files in Basewright.');
    const blob=encoding==='base64'?content:await encodeFile(new Blob([content]));
    const resource={uri:'file:///'+encodeURIComponent(filename.replace(/[\\/]/g,'_')),mimeType:mime,blob};
    const r=await request('ui/download-file',{contents:[{type:'resource',resource}]});
    if(r.isError)throw Error('The host could not save this file.');
  }
  async function readAttachment(url){
    const [path,query]=url.split('?'),[,kind,entity,id,document]=path.slice(A.length).split('/').map(decodeURIComponent);
    const q=new URLSearchParams(query);
    const params={entity,id,document};
    if(q.has('version'))params.version=Number(q.get('version'));
    if(q.has('preview'))params.preview=true;
    if(q.has('template'))params.template=q.get('template');
    const r=kind==='files'?await invoke('read_file',{id:entity}):
      await invoke(q.get('format')==='pdf'?'get_document':'workspace_html_document',params);
    const info=decode(r),part=r.content[1],resource=part?.resource;
    if(!part)throw Error(info.note||'Open this file in Basewright.');
    const blob=part.data??resource.blob??await encodeFile(new Blob([resource.text]));
    return {filename:info.name,mime:part.mimeType||resource.mimeType,encoding:'base64',content:blob,info};
  }
  // Only the two vendored modules matching this static resource can run.
  // File bytes, URLs and workspace text are never passed to import().
  let pdfModule;
  async function pdfRuntime(){
    async function source(worker){
      const text=await toolData('workspace_pdf_module',{worker});
      const bytes=new TextEncoder().encode(text);
      const hash=new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));
      if([...hash].map(n=>n.toString(16).padStart(2,'0')).join('')!==(worker?'@WORKER_SHA@':'@PDF_SHA@'))
        throw Error('The PDF viewer changed. Reopen the workspace.');
      return URL.createObjectURL(new Blob([bytes],{type:'text/javascript'}));
    }
    const [module,worker]=await Promise.all([source(false),source(true)]);
    try{
      const pdf=await import(module);
      pdf.GlobalWorkerOptions.workerSrc=worker;
      return pdf;
    }finally{URL.revokeObjectURL(module)}
  }
  async function previewPDF(container,data,closed){
    container.replaceChildren(ui.el('p','field-hint',uiText('Preparing PDF…')));
    const pdf=await (pdfModule??=pdfRuntime().catch(e=>{pdfModule=null;throw e}));
    if(!container.isConnected)return;
    const task=pdf.getDocument({data,isEvalSupported:false,enableXfa:false,useWorkerFetch:false});
    closed.then(()=>task.destroy());
    const doc=await task.promise;
    let page=1,zoom=1;
    const canvas=$('canvas'),status=$('span'),wrap=ui.el('div','app-pdf',[canvas]);
    const step=(label,delta,factor)=>ui.button({label,size:'sm',onClick:()=>{
      page+=delta;zoom+=factor;draw().catch(e=>ui.toast(e.message,{tone:'danger'}));
    }});
    const prev=step('Previous',-1,0),next=step('Next',1,0),minus=step('−',0,-.25),plus=step('+',0,.25);
    container.replaceChildren(ui.toolbar({actions:[prev,status,next,minus,plus]}),wrap);
    async function draw(){
      for(const b of [prev,next,minus,plus])b.disabled=true;
      status.textContent=page+' / '+doc.numPages+' · '+Math.round(zoom*100)+'%';
      const p=await doc.getPage(page),base=p.getViewport({scale:1});
      const width=wrap.clientWidth*zoom,scale=Math.min(width*2/base.width,Math.sqrt(12000000/(base.width*base.height)));
      const viewport=p.getViewport({scale});
      canvas.width=viewport.width;canvas.height=viewport.height;canvas.style.width=width+'px';
      await p.render({canvasContext:canvas.getContext('2d'),viewport}).promise;
      prev.disabled=page===1;next.disabled=page===doc.numPages;minus.disabled=zoom<=.5;plus.disabled=zoom>=3;
      wrap.scrollTop=0;
    }
    await draw();
  }
  function viewPdf(url,title,host){return viewDoc(url,title,true,false,host)}
  async function viewDoc(url,title,pdf,download=false,host){
    const body=$('div'),out=$('div'),err=ui.formError(out),panel=$('div');
    const save=ui.button({label:'Download',kind:'primary',icon:'download',disabled:true});
    body.append(panel,out);panel.append(ui.el('p','field-hint','Loading file…'));
    const dialog=host?null:ui.dialog({id:'dv',title:title||uiText('File'),size:'lg',layer:'nested',body,actions:[save]});
    if(host)host.append(body,save);
    try{
      const file=await readAttachment(url);
      if(!body.isConnected)return;
      save.disabled=false;
      save.onclick=()=>ui.busy(save,async()=>{try{await downloadExport(file)}catch(e){err.set(e.message)}});
      if(download){await downloadExport(file);dialog?.close();return}
      const bytes=Uint8Array.from(atob(file.content),c=>c.charCodeAt(0));
      if(file.mime==='application/pdf'||pdf){
        if(new TextDecoder().decode(bytes.slice(0,5))!=='%PDF-')throw Error('Invalid PDF');
        await previewPDF(panel,bytes,dialog?.result||new Promise(resolve=>{const ob=new MutationObserver(()=>{if(!body.isConnected){ob.disconnect();resolve()}});ob.observe(main,{childList:true,subtree:true})}));
      }else if(/^image\/(png|jpeg|gif|webp)$/.test(file.mime)){
        panel.replaceChildren($('img',{className:'app-image',alt:title,src:'data:'+file.mime+';base64,'+file.content}));
      }else if(file.mime==='text/html'&&url.startsWith(A+'/documents/')){
        panel.replaceChildren(htmlView(new TextDecoder().decode(bytes),title));
      }else if(/^(text\/|application\/(json|xml|csv))/.test(file.mime)){
        panel.replaceChildren(ui.el('pre','html-source',new TextDecoder().decode(bytes)));
      }else panel.textContent=file.filename+' · '+String(file.info.size)+' bytes';
    }catch(e){panel.replaceChildren();err.set(e.message||'Preview unavailable. Try downloading the file.')}
  }
  return {open,resize,chat,charts,plain};
}
