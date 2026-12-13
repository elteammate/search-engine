'use strict';
const $ = selector => document.querySelector(selector);
const svgNS = 'http://www.w3.org/2000/svg';
const samples = {
  intersection: 'let science = load(TITLE, "science", NONE);\nlet physics = load(CONTENT, "physics", NONE);\nlet history = load(CONTENT, "history", NONE);\n\n((science | physics) & history).limit(20)',
  difference: 'let topic = load(CONTENT, "science", NONE);\nlet excluded = load(CONTENT, "history", NONE);\n(topic & !excluded).limit(20)',
  contradiction: 'let common = load(CONTENT, "the", NONE);\ncommon.and_not(common)',
  union: 'let title = load(TITLE, "astronomy", NONE);\nlet content = load(CONTENT, "astronomy", NONE);\n\n(title | content).limit(20)',
  shared: 'let science = load(CONTENT, "science", NONE);\nlet art = load(CONTENT, "art", NONE);\nlet music = load(CONTENT, "music", NONE);\n\n((science & art) | (science & music)).limit(20)',
  space: "// Match a topic in either field, then require exploration context.\nfn topic(word) {\n    load(TITLE, word, NONE) | load(CONTENT, word, NONE)\n}\nlet destinations = topic(\"mars\") | topic(\"moon\");\nlet missions = topic(\"spacecraft\") | topic(\"mission\");\nlet context = load(CONTENT, \"nasa\", NONE) | load(CONTENT, \"soviet\", NONE);\n((destinations & missions) & context).limit(100)",
  computing: "// Three independent groups; a document must match every group.\nlet foundations = load(CONTENT, \"algorithm\", NONE) | load(CONTENT, \"data\", NONE);\nlet systems = load(CONTENT, \"computer\", NONE) | load(CONTENT, \"software\", NONE);\nlet applications = load(CONTENT, \"search\", NONE) | load(CONTENT, \"database\", NONE);\n((foundations & systems) & applications).limit(100)",
  sharedBranches: "// Reuse a compound subquery in three branches.\n// Each consumer gets its own cursor, not cached results.\nlet context = load(CONTENT, \"history\", NONE) & load(CONTENT, \"century\", NONE);\nlet science = context & (load(CONTENT, \"physics\", NONE) | load(CONTENT, \"chemistry\", NONE));\nlet arts = context & (load(CONTENT, \"music\", NONE) | load(CONTENT, \"painting\", NONE));\nlet society = context & (load(CONTENT, \"politics\", NONE) | load(CONTENT, \"economics\", NONE));\n((science | arts) | society).limit(150)",
  generated: "// Rhai loops construct a lazy query DAG; they do not read postings.\nlet topics = empty();\nfor word in [\"physics\", \"chemistry\", \"biology\", \"astronomy\", \"mathematics\"] {\n    topics = topics | load(TITLE, word, NONE) | load(CONTENT, word, NONE);\n}\nlet research = load(CONTENT, \"research\", NONE) | load(CONTENT, \"discovery\", NONE);\n(topics & research).limit(200)",
  broadScan: "// No root limit: use Profile and batch size 4096 for a broad scan.\n// The runner's result cap still applies. Results are ordered by DocId.\nlet common = load(CONTENT, \"the\", NONE) | load(CONTENT, \"of\", NONE);\nlet context = load(CONTENT, \"history\", NONE) | load(CONTENT, \"world\", NONE);\ncommon & context",
  empty: 'load(TITLE, "__no_such_term__", NONE)',
  unsupported: '// Positions are not stored yet.\nload(CONTENT, "science", POSITIONS)'
};
const colors = {load:'#8b78d1',and:'#48a899',and_not:'#b65b38',or:'#638fca',limit:'#d6a257',empty:'#a7acba'};
let response = null, recording = null, activeTab = 'plan', selectedNode = null, nodeFilter = null, eventPage = 0;
let resultPage=0, timelineChoice=0, hoveredCursor=null;
const executionLayout=document.createElement('div');executionLayout.className='execution-layout';$('#view-plan').before(executionLayout);executionLayout.append($('#view-plan'),$('#view-timeline'));
const hoverTip=document.createElement('div');hoverTip.className='trace-tooltip';hoverTip.hidden=true;hoverTip.setAttribute('role','tooltip');document.body.append(hoverTip);
let history = [];
function el(tag, attrs = {}, text) { const node=document.createElement(tag); for(const [key,value] of Object.entries(attrs)){if(key==='class') node.className=value; else node.setAttribute(key,value);} if(text!==undefined) node.textContent=text; return node; }
function svg(tag, attrs={}, text){const node=document.createElementNS(svgNS,tag); for(const [key,value] of Object.entries(attrs)) node.setAttribute(key,value); if(text!==undefined) node.textContent=text; return node;}
function pretty(value){return JSON.stringify(value,null,2);}
function number(value){return Number(value).toLocaleString();}
function ms(value){return value < .01 ? '< 0.01 ms' : value.toFixed(2)+' ms';}
function duration(ns){return ns >= 1e6 ? (ns/1e6).toFixed(2)+' ms' : (ns/1000).toFixed(1)+' µs';}
// Quote only integer tokens outside JSON strings that would lose precision.
// Payload pages preserve exact 64-bit IDs; exports are downloaded directly from the server.
function losslessParse(json){return JSON.parse(json.replace(/("(?:\\.|[^"\\])*")|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/g,(match,string,num)=>{if(string)return match;if(!/[.eE]/.test(num) && (BigInt(num)>9007199254740991n || BigInt(num)<-9007199254740991n)) return JSON.stringify(num);return match;}));}
function setScript(value){$('#script').value=value; updateLines();}
function updateLines(){const count=$('#script').value.split('\n').length;$('#line-numbers').textContent=Array.from({length:count},(_,i)=>i+1).join('\n');$('#line-numbers').scrollTop=$('#script').scrollTop;}
function level(){return $('input[name=level]:checked').value;}
function updateLevel(){const hints={profile:'Stage timings only. Lowest recording overhead.',trace:'Cursor activity and wakeups. Batch buffers omitted.',full:'Complete buffers and replies. Replayable when complete.'};$('.levels').title=hints[level()];}
function notice(message,error=false){$('#notice').hidden=!message;$('#notice').textContent=message;$('#notice').classList.toggle('error',error);}
function safeStore(key,value){try{localStorage.setItem(key,value);}catch{}}
function loadHistory(){try{history=JSON.parse(localStorage.getItem('query-lab-history')||'[]').slice(0,5);}catch{history=[];}renderHistory();}
function renderHistory(){const box=$('#history');box.replaceChildren();if(!history.length){box.append(el('p',{class:'subtle'},'Your runs will appear here.'));return;}history.forEach(run=>{const button=el('button',{class:'history-item'});const left=el('span');left.append(el('strong',{},run.script.split('\n').find(s=>s.trim()&&!s.trim().startsWith('//'))||'Query'),el('span',{},run.level+' · '+run.time));button.append(left,el('span',{},run.error?'Error':run.count+' docs'));button.onclick=()=>{setScript(run.script);const input=$('input[name=level][value="'+run.level+'"]');if(input)input.checked=true;updateLevel();$('#run-status').textContent='Experiment restored. Run to update the analysis.';};box.append(button);});}
function tab(name){if(name==='timeline')name='plan';activeTab=name;document.querySelectorAll('[data-tab]').forEach(button=>{const active=button.dataset.tab===name;button.setAttribute('aria-selected',active);button.tabIndex=active?0:-1;});executionLayout.hidden=name!=='plan';document.querySelectorAll('.view').forEach(view=>view.hidden=name==='plan'?!['view-plan','view-timeline'].includes(view.id):view.id!=='view-'+name);clearTimelineHover();if(name==='plan')renderTimeline();if(name==='events')renderEvents();if(name==='results')renderResults();}
document.querySelectorAll('[data-tab]').forEach(button=>{button.onclick=()=>tab(button.dataset.tab);button.onkeydown=event=>{if(['ArrowLeft','ArrowRight'].includes(event.key)){event.preventDefault();const names=['plan','results','events'];const next=(names.indexOf(activeTab)+(event.key==='ArrowRight'?1:2))%3;tab(names[next]);$('#tab-'+names[next]).focus();}};});
$('#execution-focus').onclick=()=>{const focused=document.body.classList.toggle('execution-focus');$('#execution-focus').textContent=focused?'Show editor':'Focus execution';$('#execution-focus').setAttribute('aria-pressed',focused);graphView=null;requestAnimationFrame(()=>{renderPlan();if(activeTab==='plan')renderTimeline();});};
$('#example').onchange=()=>{setScript(samples[$('#example').value]);$('#run-status').textContent='Example loaded. Run to inspect it.';};
$('#script').addEventListener('input',updateLines);$('#script').addEventListener('scroll',updateLines);
$('#script').addEventListener('keydown',event=>{if(event.key==='Tab'){event.preventDefault();const input=event.target;input.setRangeText('  ',input.selectionStart,input.selectionEnd,'end');updateLines();}});
document.querySelectorAll('input[name=level]').forEach(input=>input.onchange=updateLevel);
document.addEventListener('keydown',event=>{if((event.ctrlKey||event.metaKey)&&event.key==='Enter'){event.preventDefault();if(!$('#run').disabled)runQuery();}});
$('#clear-history').onclick=()=>{history=[];safeStore('query-lab-history','[]');renderHistory();};
$('#run').onclick=runQuery;
async function runQuery(){
  if($('#run').disabled)return;
  const resultLimit=Number($('#result-cap').value),batchSize=Number($('#batch-size').value);
  if(!Number.isInteger(resultLimit)||resultLimit<1||resultLimit>1000000||!Number.isInteger(batchSize)||batchSize<1||batchSize>4096){notice('Choose a result cap from 1–1,000,000 and a batch size from 1–4,096.',true);return;}
  const request={script:$('#script').value,level:level(),result_limit:resultLimit,batch_size:batchSize};
  $('#run').disabled=true;$('#run span').textContent='◌  Running…';$('#run-status').textContent='Running on the Monoio query worker…';notice('');
  try{
    const res=await fetch('/api/query',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(request)});
    if(!res.ok){const text=await res.text();let message=text;try{message=JSON.parse(text).error||text;}catch{}throw Error(message||'Request failed ('+res.status+')');}
    response=await res.json();hoveredCursor=null;response.logicalPlan=response.plan;response.plan=response.execution_plan||response.plan;clearTimelineHover();intervalCache.clear();for(const controller of pageRequests.values())controller.abort();pageRequests.clear();recording=response.recording;selectedNode=response.plan?.root??null;nodeFilter=null;eventPage=0;resultPage=0;timelineView=null;graphView=null;
    $('#event-filter').value='';
    $('#event-detail').textContent='Select an event to inspect its recorded payload.';
    $('#timeline-detail').textContent='';
    renderAll();
    const messages=[];
    if(response.error)messages.push(response.error.stage.toUpperCase()+': '+response.error.message);
    if(response.truncated)messages.push('Result cap reached. The runner stopped after confirming there are more matches; this is an intentionally partial traversal.');
    if(!response.trace_complete)messages.push('Recording incomplete: '+number(recording.dropped_records)+' records dropped, '+recording.open_contexts.length+' contexts still open, '+number(recording.serialization_failures)+' capture failures. This recording cannot be replayed.');
    notice(messages.join(' '),!!response.error);
    $('#run-status').textContent=response.error?'Query failed · inspect the recorded details.':'Finished in '+ms(response.timings.total_ms)+' · '+response.result_count+' documents';
    history.unshift({script:request.script,level:request.level,count:response.result_count,error:!!response.error,time:new Date().toLocaleTimeString([],{hour:'2-digit',minute:'2-digit'})});history=history.slice(0,5);safeStore('query-lab-history',JSON.stringify(history));safeStore('query-lab-script',request.script);renderHistory();
  }catch(error){notice(error.message,true);$('#run-status').textContent='Run failed. Previous analysis, if any, is unchanged.';}
  finally{$('#run').disabled=false;$('#run span').textContent='▶  Run query';}
}
const pageRequests=new Map();
async function runData(channel,path,params={}){
  if(!response)return null;
  pageRequests.get(channel)?.abort();const controller=new AbortController();pageRequests.set(channel,controller);
  const id=response.id;
  try{const res=await fetch('/api/runs/'+encodeURIComponent(id)+'/'+path+'?'+new URLSearchParams(params),{signal:controller.signal,cache:'no-store'});
    const data=losslessParse(await res.text());if(controller.signal.aborted||response.id!==id)return null;
    if(!res.ok)throw Error(data.error||'Page request failed');return data;
  }catch(error){if(error.name!=='AbortError'&&response?.id===id)notice(error.message,true);return null;}
}
async function showRecord(channel,sequence,box,extra={}){
  box.textContent='Loading recorded payload…';const record=await runData(channel,'record/'+sequence);
  if(record&&box.isConnected)box.textContent=pretty({...extra,record});
}
function renderAll(){
  $('#metric-total').textContent=ms(response.timings.total_ms);$('#metric-execution').textContent=ms(response.timings.execute_ms);$('#phase-breakdown').textContent='Build '+ms(response.timings.build_ms)+' · plan '+ms(response.timings.plan_ms);
  $('#metric-results').textContent=number(response.result_count);$('#results-subtitle').textContent=response.truncated?'Capped · more matches available':'Ascending DocId order';$('#metric-events').textContent=number(recording.count);
  $('#trace-quality').textContent=!response.trace_complete?'Incomplete recording':response.replayable?'Full · replayable':recording.level==='profile'?'Profile · stage spans':'Trace · buffers omitted';
  $('#results-count').textContent=response.result_count;$('#plan-count').textContent=reachable().length;$('#download').disabled=false;$('#plan-text').textContent=response.plan_text||'Planning did not produce an execution plan.';
  renderPlan();if(activeTab==='results')renderResults();if(activeTab==='events')renderEvents();if(activeTab==='plan')renderTimeline();
}
function reachable(){if(!response?.plan)return[];const seen=new Set(),stack=[response.plan.root];while(stack.length){const id=stack.pop();if(seen.has(id))continue;seen.add(id);const op=response.plan.nodes[id].operation;stack.push(...children(op));}return[...seen].sort((a,b)=>a-b);}
function children(op){if(op.operator==='and'||op.operator==='or'||op.operator==='and_not')return[op.lhs,op.rhs];if(op.operator==='limit')return[op.input];return[];}
function title(op){return op.operator.charAt(0).toUpperCase()+op.operator.slice(1);}
function description(op){if(op.operator==='load')return op.field+' / '+op.term;if(op.operator==='and')return op.strategy;if(op.operator==='limit')return 'at most '+op.count+' documents';if(op.operator==='or')return 'deduplicated union';if(op.operator==='and_not')return 'positive documents excluding negative matches';return 'no matching documents';}
// Only fetch the hovered operation, never the complete recording. Keep a small cache.
const intervalCache=new Map();let hoverTimer,hoverKey=null,hoverGeneration=0;
function setCorrelatedCursor(id,reveal=false){
  hoveredCursor=id;
  if(reveal&&id!==null&&timelineView?.lanes){
    const lane=timelineView.lanes.find(t=>t.cursor===id),box=$('#timeline');
    if(lane){if(lane.y<box.scrollTop)box.scrollTop=lane.y;else if(lane.y+lane.height>box.scrollTop+box.clientHeight)box.scrollTop=lane.y+lane.height-box.clientHeight;}
  }
  document.querySelectorAll('#graph [data-cursor]').forEach(node=>node.classList.toggle('correlated',id!==null&&Number(node.dataset.cursor)===id));
  cancelAnimationFrame(timelineFrame);timelineFrame=requestAnimationFrame(drawTimeline);
}
function clearTimelineHover(){clearTimeout(hoverTimer);hoverKey=null;hoverGeneration++;hoverTip.hidden=true;pageRequests.get('hover-end')?.abort();pageRequests.get('hover-start')?.abort();}
async function intervalPayload(item,channel){
  const key=response.id+':'+item.sequence;
  if(intervalCache.has(key))return intervalCache.get(key);
  const end=await runData(channel+'-end','record/'+item.sequence);if(!end)return null;
  const start=item.request_sequence===undefined?null:await runData(channel+'-start','record/'+item.request_sequence);if(item.request_sequence!==undefined&&!start)return null;
  const payload={start,end};intervalCache.set(key,payload);if(intervalCache.size>16)intervalCache.delete(intervalCache.keys().next().value);return payload;
}
function hoverTimelineItem(item,event){
  if(!item){clearTimelineHover();return;}
  if(item.flow){clearTimelineHover();hoverTip.hidden=false;hoverTip.textContent=`c${item.flow.from} → c${item.flow.to} · ${item.flow.operation} · ${item.flow.count} DocIds\n`+item.flow.docs.map(d=>d.id+' ('+d.kind+')').join(', ')+(item.flow.count>item.flow.docs.length?' …':'');hoverTip.style.left=Math.max(8,Math.min(window.innerWidth-360,event.clientX+16))+'px';hoverTip.style.top=Math.max(8,Math.min(window.innerHeight-280,event.clientY+16))+'px';return;}
  hoverTip.style.left=Math.max(8,Math.min(window.innerWidth-360,event.clientX+16))+'px';
  hoverTip.style.top=Math.max(8,Math.min(window.innerHeight-280,event.clientY+16))+'px';
  const key=response.id+':'+item.track+':'+item.start+':'+item.sequence;
  if(key===hoverKey)return;
  clearTimelineHover();hoverKey=key;const generation=hoverGeneration;
  hoverTimer=setTimeout(async()=>{
    hoverTip.hidden=false;hoverTip.textContent='Loading operation…';
    if(item.count>1){hoverTip.textContent=item.count+' grouped intervals. Zoom in to inspect individual operations; no combined document set is inferred.';return;}
    const payload=await intervalPayload(item,'hover');
    if(generation!==hoverGeneration)return;
    if(payload)renderInterval(hoverTip,item,payload,true);else hoverTip.textContent='This operation is unavailable.';
  },180);
}
// Summarize only the completed prefix. Untouched buffer slots are not results.
function describeInterval(request={},outcome={},level='full'){
  const op=request.operation||outcome.operation||'event',completion=outcome.completion||{},status=completion.status;
  const sections=[],notes=[];const add=(label,items,tone='neutral')=>{if(items.length)sections.push({label,items:items.map(String),tone});};
  const targets=op==='advance'?[request.target]:Array.isArray(request.targets)?request.targets:[];
  if(targets.length)add('Requested targets',targets);
  if(op==='next_batch')notes.push('Requested capacity: '+(Array.isArray(request.before)?request.before.length:request.before?.length??'unknown')+' documents.');
  if(status==='pending'){notes.push('Pending: this poll returned no result. Buffered work may continue on resumption.');return {op,status,sections,notes};}
  if(status==='error'){notes.push('Failed: '+(completion.value?.message||'I/O error')+'. Any partially written batch is discarded.');return {op,status,sections,notes};}
  if(status!=='ready'){notes.push('No document reply for this event.');return {op,status,sections,notes};}
  const result=completion.value;
  if(op==='next'){
    if(result===null)notes.push('Exhausted: no document returned.');else add('Returned · consumed',[result],'match');
  }else if(op==='next_batch'){
    const n=Number(result);notes.push(n+' documents returned.');
    if(Array.isArray(outcome.after))add('Returned · consumed',outcome.after.slice(0,n),'match');
    else notes.push('Document IDs were omitted at this tracing level.');
    if(n===0)notes.push('Exhausted (unless the requested capacity was zero).');
  }else if(op==='advance'||op==='advance_batch'){
    const n=op==='advance'?1:Number(result),values=op==='advance'?[result]:Array.isArray(outcome.after)?outcome.after.slice(0,n):null;
    if(values){
      const found=[],missed=[],ended=[];
      values.forEach((v,i)=>{if(v?.result==='found')found.push(v.doc);else if(v?.result==='not_found')missed.push(String(targets[i]??'?')+' → next '+v.doc);else if(v?.result==='end')ended.push(targets[i]??'?');});
      add('Matched · positioned, not consumed',found,'match');add('Not matched · next available ID',missed,'miss');add('Exhausted targets',ended,'miss');
    }else notes.push(n+' targets completed; reply buffers were omitted at this tracing level.');
    if(targets.length>n)add('Not completed in this poll',targets.slice(n),'waiting');
    notes.push('Advance leaves its positioned document unread. A later next consumes it.');
  }
  notes.push('Only this cursor operation is shown. IDs skipped internally and final-query rejection reasons are not recorded.');
  return {op,status,sections,notes};
}
function renderInterval(box,item,payload,compact){
  box.replaceChildren();
  const request=payload.start?.value?.request||{},outcome=payload.end?.value?.outcome||{};
  const model=describeInterval(request,outcome,recording.level);
  const node=response.plan?.nodes[item.cursor];
  box.append(el('h3',{},(node?title(node.operation)+' · cursor '+item.cursor:'Stage / event')+' · '+model.op.replaceAll('_',' ')),el('p',{class:'subtle'},duration(item.end-item.start)+' · '+(model.status||item.label)));
  for(const section of model.sections){
    const group=el('section',{class:'semantic-group '+section.tone});group.append(el('strong',{},section.label+' ('+section.items.length+')'));
    const chips=el('div',{class:'semantic-ids'});let shown=0;
    const more=el('button',{class:'secondary small'},'Show more');
    const draw=()=>{const end=Math.min(section.items.length,shown+(compact?8:40));for(;shown<end;shown++)chips.append(el('span',{},section.items[shown]));more.hidden=shown===section.items.length;};
    draw();group.append(chips);if(compact&&shown<section.items.length)group.append(el('span',{class:'subtle'},' + '+(section.items.length-shown)+' more · click interval to inspect'));else if(!compact){more.onclick=draw;group.append(more);}box.append(group);
  }
  for(const note of model.notes)box.append(el('p',{class:'semantic-note'},note));
  if(!compact){const raw=el('details');raw.append(el('summary',{},'Raw request and reply'),el('pre',{},pretty(payload)));box.append(raw);}
}

let graphView=null;
function graphNavigation(canvas,width,height){
  const box=$('#graph');
  const fit=()=>{const ratio=Math.max(1,box.clientWidth)/Math.max(1,box.clientHeight),w=Math.max(width,height*ratio)*1.08;graphView={x:(width-w)/2,y:(height-w/ratio)/2,w,h:w/ratio};apply();};
  const apply=()=>{canvas.setAttribute('viewBox',`${graphView.x} ${graphView.y} ${graphView.w} ${graphView.h}`);};
  const zoom=(factor,ax=.5,ay=.5)=>{const v=graphView,newWidth=Math.max(40,Math.min(width*16,v.w/factor)),scale=newWidth/v.w;v.x+=v.w*ax*(1-scale);v.y+=v.h*ay*(1-scale);v.w*=scale;v.h*=scale;apply();};
  if(!graphView)fit();else apply();
  $('#graph-fit').onclick=fit;$('#graph-in').onclick=()=>zoom(1.3);$('#graph-out').onclick=()=>zoom(1/1.3);
  canvas.setAttribute('tabindex','0');canvas.setAttribute('aria-label','Execution plan graph. Drag to pan; scroll to zoom; arrow keys pan; Home fits the plan.');
  let drag=null,suppressClick=false;
  canvas.onpointerdown=e=>{if(e.button!==0)return;drag={x:e.clientX,y:e.clientY,v:{...graphView},moved:false};suppressClick=false;};
  canvas.onpointermove=e=>{if(!drag)return;const dx=e.clientX-drag.x,dy=e.clientY-drag.y;if(Math.abs(dx)+Math.abs(dy)>3){drag.moved=true;canvas.setPointerCapture(e.pointerId);canvas.classList.add('dragging');}if(drag.moved){const rect=canvas.getBoundingClientRect();graphView.x=drag.v.x-dx/rect.width*drag.v.w;graphView.y=drag.v.y-dy/rect.height*drag.v.h;apply();}};
  const release=e=>{if(!drag)return;suppressClick=drag.moved;drag=null;canvas.classList.remove('dragging');if(canvas.hasPointerCapture(e.pointerId))canvas.releasePointerCapture(e.pointerId);};canvas.onpointerup=release;canvas.onpointercancel=release;canvas.onpointerleave=e=>{if(drag&&!drag.moved)release(e);};
  canvas.addEventListener('click',e=>{if(suppressClick){e.preventDefault();e.stopPropagation();suppressClick=false;}},true);
  canvas.addEventListener('wheel',e=>{e.preventDefault();const rect=canvas.getBoundingClientRect();zoom(Math.exp(-Math.max(-200,Math.min(200,e.deltaY))*.005),(e.clientX-rect.left)/rect.width,(e.clientY-rect.top)/rect.height);},{passive:false});
  canvas.onkeydown=e=>{if(e.key==='Home'){e.preventDefault();fit();}else if(['+','=','-'].includes(e.key)){e.preventDefault();zoom(e.key==='-'?1/1.3:1.3);}else if(e.key.startsWith('Arrow')){e.preventDefault();if(e.key==='ArrowLeft')graphView.x-=graphView.w*.1;if(e.key==='ArrowRight')graphView.x+=graphView.w*.1;if(e.key==='ArrowUp')graphView.y-=graphView.h*.1;if(e.key==='ArrowDown')graphView.y+=graphView.h*.1;apply();}};
}
function renderPlan(){const container=$('#graph');container.replaceChildren();if(!response?.plan){const empty=el('div',{class:'empty'});empty.append(el('span',{},'◇'),el('h3',{},response?.error?'No executable plan':'A plan starts with a query'),el('p',{},response?.error?'Review the error above and adjust your query.':'Run a query to see its graph.'));container.append(empty);$('#node-detail').textContent='No node selected.';$('#storage-detail').hidden=true;return;}
  const plan=response.plan,ids=reachable(),depths=new Map();function depth(id){if(depths.has(id))return depths.get(id);const d=Math.max(-1,...children(plan.nodes[id].operation).map(depth))+1;depths.set(id,d);return d;}ids.forEach(depth);
  const maxDepth=Math.max(...depths.values()),columns=Array.from({length:maxDepth+1},()=>[]);ids.forEach(id=>columns[depths.get(id)].push(id));
  const width=Math.max(540,(maxDepth+1)*168+35),height=Math.max(340,Math.max(...columns.map(c=>c.length))*104+40),positions=new Map();
  columns.forEach((column,d)=>column.forEach((id,i)=>positions.set(id,{x:22+d*168,y:(height/(column.length+1))*(i+1)-34})));
  const canvas=svg('svg',{viewBox:`0 0 ${width} ${height}`,role:'group','aria-label':'Execution plan graph',preserveAspectRatio:'none'});
  const defs=svg('defs');const marker=svg('marker',{id:'arrow',viewBox:'0 0 8 8',refX:7,refY:4,markerWidth:5,markerHeight:5,orient:'auto'});marker.append(svg('path',{d:'M 0 1 L 7 4 L 0 7',fill:'none',stroke:'#bfc4d6','stroke-width':1.3}));defs.append(marker);canvas.append(defs);
  ids.forEach(id=>{const end=positions.get(id);children(plan.nodes[id].operation).forEach(child=>{const start=positions.get(child);const port=children(plan.nodes[id].operation).indexOf(child);const x1=start.x+138,y1=start.y+34,x2=end.x,y2=end.y+(children(plan.nodes[id].operation).length===2?(port===0?24:50):34);canvas.append(svg('path',{d:`M${x1},${y1} C${x1+18},${y1} ${x2-18},${y2} ${x2},${y2}`,class:'edge'+(id===selectedNode||child===selectedNode?' active':''),'marker-end':'url(#arrow)'}));});});
  ids.forEach(id=>{const node=plan.nodes[id],op=node.operation,p=positions.get(id),color=colors[op.operator];const group=svg('g',{class:'node'+(selectedNode===id?' selected':''),'data-cursor':id,role:'button',tabindex:0,'aria-label':`Cursor ${id}: ${title(op)} ${description(op)}`,transform:`translate(${p.x},${p.y})`});group.append(svg('rect',{x:0,y:0,width:138,height:68,rx:8,fill:'#fff',stroke:'#e0e3ed'}),svg('rect',{x:10,y:12,width:6,height:6,rx:2,fill:color}),svg('text',{x:23,y:19,fill:'#555e77','font-size':11,'font-weight':600},title(op)),svg('text',{x:126,y:19,fill:'#b0b4c5','font-size':9,'text-anchor':'end'},'c'+id));if(children(op).length===2){for(const [label,y] of [['L',24],['R',50]]){group.append(svg('circle',{cx:0,cy:y,r:3,fill:'#7565d6'}),svg('text',{x:5,y:y+3,fill:'#6354a0','font-size':8},label));}}group.onpointerenter=()=>setCorrelatedCursor(id,true);group.onpointerleave=()=>setCorrelatedCursor(null);group.onfocus=()=>setCorrelatedCursor(id,true);group.onblur=()=>setCorrelatedCursor(null);const detail=description(op);group.append(svg('text',{x:16,y:38,fill:'#858ca2','font-size':9,'font-family':'monospace'},detail.length>23?detail.slice(0,21)+'…':detail),svg('text',{x:16,y:61,fill:'#a9aebe','font-size':8},'~'+number(node.estimated_docs)+' docs'));group.append(svg('title',{},description(op)+' · estimated '+node.estimated_docs+' docs'));const select=()=>{selectedNode=id;renderPlan();};group.onclick=select;group.onkeydown=event=>{if(event.key==='Enter'||event.key===' '){event.preventDefault();select();}};canvas.append(group);});container.append(canvas);graphNavigation(canvas,width,height);renderNode();renderStorage();setCorrelatedCursor(hoveredCursor);
}
function renderNode(){const box=$('#node-detail');box.replaceChildren();if(selectedNode===null||!response.plan)return;const node=response.plan.nodes[selectedNode],op=node.operation;box.append(el('h3',{class:'node-heading'},title(op)+' · cursor '+selectedNode),el('p',{},description(op)));
  const stats=node.stats||{instances:0,polls:0,duration_ns:0,pending:0};const facts=el('div',{class:'node-facts'});for(const [name,value]of [['Estimated docs',number(node.estimated_docs)],['Inputs',children(op).map(id=>'c'+id).join(', ')||'Posting source'],['Physical DAG node','#'+node.physical],['Cursor recorded',node.recorded?'Yes':'No'],['Cursor instances',1],['Polls',recording.level==='profile'?'Not recorded':stats.polls],['Inclusive poll time',recording.level==='profile'?'Not recorded':duration(stats.duration_ns)],['Pending replies',recording.level==='profile'?'Not recorded':stats.pending]]){const row=el('div');row.append(el('span',{},name),el('strong',{},String(value)));facts.append(row);}box.append(facts);const button=el('button',{class:'secondary small',style:'margin-top:18px'},'Inspect node events →');button.disabled=recording.level==='profile';button.onclick=()=>{nodeFilter=selectedNode;eventPage=0;tab('events');};box.append(button);}
async function renderResults(){
  const box=$('#results');if(!response)return;box.textContent='Loading results…';
  const data=await runData('results','results',{page:resultPage,q:$('#result-filter').value});if(!data)return;
  box.replaceChildren();resultPage=data.page;
  $('#result-description').textContent=`${number(data.total)} matching returned documents of ${number(response.result_count)}${response.truncated?' · result cap reached':''}.`;
  box.append(pager(data.total,data.page,data.size,'Results',page=>{resultPage=page;renderResults();}).node);
  if(!data.items.length){box.append(el('div',{class:'empty'},'No matching documents.'));return;}
  for(const hit of data.items){const article=el('article',{class:'result-card'}),body=el('div'),link=el('a',{class:'result-title'},hit.title);try{const url=new URL(hit.url);if(['https:','http:'].includes(url.protocol)){link.href=url.href;link.target='_blank';link.rel='noopener noreferrer';}}catch{}const raw=el('a',{href:'/api/documents/'+encodeURIComponent(hit.id)+'/raw',target:'_blank',rel:'noopener',class:'result-raw'},'Open raw document');body.append(link,el('p',{class:'result-snippet'},hit.snippet),el('div',{class:'result-url'},hit.url),raw);article.append(el('span',{class:'result-id'},'#'+hit.id),body);box.append(article);}
}
$('#result-filter').oninput=debounce(()=>{resultPage=0;renderResults();});
let timelineView=null, timelineFrame=0, timelineFetchTimer;
function operationColor(item){return ({next:"#397bc2",next_batch:"#168b82",advance:"#8955bd",advance_batch:"#c57b27"})[item.operation||item.label]||(item.wake?"#a87836":"#8492a6");}
function timelineWindow(start,span){
  if(!timelineView?.data)return;
  const {min,max}=timelineView.data;span=Math.min(max-min,Math.max(1,span));
  timelineView.start=Math.max(min,Math.min(max-span,start));timelineView.end=timelineView.start+span;
  $('#zoom').value=Math.log2((max-min)/span);
  pageRequests.get('timeline')?.abort();
  cancelAnimationFrame(timelineFrame);timelineFrame=requestAnimationFrame(drawTimeline);
  clearTimeout(timelineFetchTimer);timelineFetchTimer=setTimeout(renderTimeline,100);
}
function timelineZoom(factor,anchor=.5){const v=timelineView;if(!v?.data)return;const span=v.end-v.start;timelineWindow(v.start+span*anchor-span/factor*anchor,span/factor);}
async function renderTimeline(){
  if(!recording)return;
  const box=$('#timeline'),key=response.id+':'+$('#execution-only').checked;
  if(timelineView?.key!==key){timelineView={key,start:null,end:null,data:null};$('#zoom').value=0;}
  const view=timelineView;
  const params={execution_only:$('#execution-only').checked,mode:$('#track-mode').value,pixels:Math.max(32,Math.min(2048,Math.round(box.clientWidth-120)))};
  if(view.start!==null){params.start=Math.floor(view.start);params.end=Math.max(params.start+1,Math.ceil(view.end));}
  const data=await runData('timeline','timeline',params);if(!data||view!==timelineView)return;
  view.data=data;view.start=data.start;view.end=data.end;
  if(!view.canvas){
    box.replaceChildren();const canvas=el('canvas',{tabindex:0,role:'img','aria-label':'Execution timeline. Drag to pan; scroll to zoom; arrow keys pan; plus and minus zoom; Home fits the whole run.'});box.append(canvas);view.canvas=canvas;
    let drag=null;
    canvas.onpointerleave=()=>{clearTimelineHover();setCorrelatedCursor(null);};
    canvas.onpointerdown=e=>{if(e.button!==0)return;clearTimelineHover();canvas.focus();canvas.setPointerCapture(e.pointerId);drag={x:e.clientX,y:e.clientY,start:view.start,span:view.end-view.start,top:box.scrollTop,moved:false};canvas.classList.add('dragging');};
    canvas.onpointermove=e=>{if(!drag){const r=canvas.getBoundingClientRect(),hit=view.hits?.findLast(h=>e.clientX-r.left>=h.x&&e.clientX-r.left<=h.x+h.w&&e.clientY-r.top>=h.y&&e.clientY-r.top<=h.y+(h.h||15));const lane=view.lanes?.find(t=>e.clientY-r.top>=t.y&&e.clientY-r.top<t.y+t.height);setCorrelatedCursor(hit?hit.item.cursor??null:lane?.cursor??null);hoverTimelineItem(hit?.item,e);return;}
      const dx=e.clientX-drag.x,dy=e.clientY-drag.y;if(Math.abs(dx)+Math.abs(dy)>3)drag.moved=true;
      if(drag.moved){box.scrollTop=drag.top-dy;timelineWindow(drag.start-dx/view.chartWidth*drag.span,drag.span);}
    };
    const release=e=>{if(!drag)return;const moved=drag.moved;drag=null;canvas.classList.remove('dragging');if(canvas.hasPointerCapture(e.pointerId))canvas.releasePointerCapture(e.pointerId);if(moved||e.type==='pointercancel')return;
      const r=canvas.getBoundingClientRect(),hit=view.hits?.findLast(h=>e.clientX-r.left>=h.x&&e.clientX-r.left<=h.x+h.w&&e.clientY-r.top>=h.y&&e.clientY-r.top<=h.y+(h.h||15));if(hit)selectTimelineItem(hit.item);
    };canvas.onpointerup=release;canvas.onpointercancel=release;
    canvas.addEventListener('wheel',e=>{e.preventDefault();const r=canvas.getBoundingClientRect();if(e.shiftKey)timelineWindow(view.start+e.deltaY/view.chartWidth*(view.end-view.start),view.end-view.start);else timelineZoom(Math.exp(-Math.max(-200,Math.min(200,e.deltaY))*.005),Math.max(0,Math.min(1,(e.clientX-r.left-view.labelWidth)/view.chartWidth)));},{passive:false});
    canvas.onkeydown=e=>{if(['ArrowLeft','ArrowRight','+','=','-','Home'].includes(e.key)){e.preventDefault();if(e.key==='Home')timelineWindow(view.data.min,view.data.max-view.data.min);else if(e.key==='ArrowLeft'||e.key==='ArrowRight')timelineWindow(view.start+(e.key==='ArrowLeft'?-.2:.2)*(view.end-view.start),view.end-view.start);else timelineZoom(e.key==='-'?1/1.5:1.5);}};
  }
  drawTimeline();
}
function drawTimeline(){
  const v=timelineView;if(!v?.data||!v.canvas)return;const data=v.data,box=$('#timeline'),width=Math.max(240,box.clientWidth),labelWidth=Math.min(180,Math.max(95,width*.23)),chartWidth=width-labelWidth-12,span=v.end-v.start;
  let height=32;const tracks=new Map(data.tracks.map(track=>{const row={...track,y:height,height:42+track.depth*19};height+=row.height;return[track.id,row];}));height=Math.max(100,height+8);v.lanes=[...tracks.values()];
  const canvas=v.canvas,dpr=window.devicePixelRatio||1;canvas.style.width=width+'px';canvas.style.height=height+'px';canvas.width=Math.round(width*dpr);canvas.height=Math.round(height*dpr);const ctx=canvas.getContext('2d');ctx.scale(dpr,dpr);ctx.font='10px monospace';ctx.fillStyle='#fbfcff';ctx.fillRect(0,0,width,height);v.hits=[];v.chartWidth=chartWidth;v.labelWidth=labelWidth;
  const ticks=Math.max(1,Math.floor(chartWidth/90));for(let tick=0;tick<=ticks;tick++){const x=labelWidth+chartWidth*tick/ticks;ctx.strokeStyle='#e5e7f0';ctx.beginPath();ctx.moveTo(x,28);ctx.lineTo(x,height);ctx.stroke();ctx.fillStyle='#737b91';ctx.textAlign=tick===ticks?'right':'left';ctx.fillText(duration(v.start+span*tick/ticks),x,17);}
  ctx.textAlign='left';for(const track of tracks.values()){if(hoveredCursor!==null&&(track.cursor===hoveredCursor||data.items.some(i=>i.track===track.id&&i.cursor===hoveredCursor))){ctx.fillStyle='#ede8ff';ctx.fillRect(0,track.y,width,track.height);}ctx.fillStyle='#737b91';ctx.save();ctx.beginPath();ctx.rect(0,track.y,labelWidth-8,track.height);ctx.clip();const instance=track.cursor===null||track.cursor===undefined?null:response.plan?.nodes[track.cursor];const label=instance?'c'+track.cursor+' · '+title(instance.operation)+(instance.operation.term?' / '+instance.operation.term:''):track.name;ctx.fillText(label,8,track.y+23);ctx.restore();ctx.strokeStyle='#e5e7f0';ctx.beginPath();ctx.moveTo(0,track.y+track.height);ctx.lineTo(width,track.y+track.height);ctx.stroke();}
  ctx.save();ctx.beginPath();ctx.rect(labelWidth,28,chartWidth,height);ctx.clip();
  for(const item of data.items){
    if(item.end<v.start||item.start>v.end)continue;
    const track=tracks.get(item.track),x=labelWidth+(item.start-v.start)/span*chartWidth,y=track.y+10+item.depth*19,w=Math.max(2,(item.end-item.start)/span*chartWidth),color=operationColor(item);
    ctx.fillStyle=color;ctx.globalAlpha=item.pending?.22:.8;ctx.fillRect(x,y,w,15);ctx.globalAlpha=1;
    ctx.strokeStyle=color;ctx.lineWidth=1;
    if(item.pending)ctx.strokeRect(x,y,w,15);
    // A single start tick is exact only for an unaggregated call.
    if(item.count===1){ctx.beginPath();ctx.moveTo(x+.5,y-5);ctx.lineTo(x+.5,y+19);ctx.stroke();}
    else {ctx.fillRect(x,y,w,3);}
    if(item.cursor===hoveredCursor){ctx.strokeStyle='#273449';ctx.strokeRect(x,y,w,15);}
    if(w>85){ctx.save();ctx.beginPath();ctx.rect(x+3,y,w-6,15);ctx.clip();ctx.fillStyle=item.pending?color:'#fff';ctx.fillText(item.count>1?item.count+' × '+(item.operation||item.label):(item.operation||item.label),x+4,y+11);ctx.restore();}
    const left=Math.max(labelWidth,x);v.hits.push({x:left,y,w:Math.max(2,Math.min(width-12,x+w)-left),item});
  }
  // Each arrow is a recorded child reply to its active parent, at reply time.
  // Re-check zoom while panning/zooming ahead of the next server response.
  if((data.max-data.min)/span>=4){
    const flowHits=[];
    for(const flow of data.flows||[]){
      if(flow.time<v.start||flow.time>v.end)continue;
      const from=tracks.get(flow.from_track),to=tracks.get(flow.to_track);if(!from||!to)continue;
      const x=labelWidth+(flow.time-v.start)/span*chartWidth,y1=from.y+17+flow.from_depth*19,y2=to.y+17+flow.to_depth*19,dir=Math.sign(y2-y1);
      const related=hoveredCursor===flow.from||hoveredCursor===flow.to;
      ctx.strokeStyle=related?'#243950':'#60768b';ctx.fillStyle=ctx.strokeStyle;ctx.lineWidth=related?1.5:.75;ctx.globalAlpha=hoveredCursor===null||related?.8:.2;
      ctx.beginPath();ctx.moveTo(x,y1);ctx.lineTo(x,y2);ctx.stroke();
      ctx.beginPath();ctx.moveTo(x,y2);ctx.lineTo(x-3,y2-dir*5);ctx.lineTo(x+3,y2-dir*5);ctx.closePath();ctx.fill();
      ctx.globalAlpha=1;ctx.lineWidth=1;
      const item={...flow,cursor:flow.from,start:flow.start,end:flow.end,count:1,flow};
      flowHits.push({x:x-4,y:Math.min(y1,y2),w:8,h:Math.abs(y2-y1),item});
    }
    // Bars win hit testing at the endpoints; the line between them reveals IDs.
    v.hits.unshift(...flowHits);
  }
  if(v.selected?.count===1){
    ctx.strokeStyle='#35445e';ctx.setLineDash([3,3]);
    for(const time of [v.selected.start,v.selected.end]){const x=labelWidth+(time-v.start)/span*chartWidth;ctx.beginPath();ctx.moveTo(x,28);ctx.lineTo(x,height);ctx.stroke();}
    ctx.setLineDash([]);
  }
  ctx.restore();
  $('#timeline-description').textContent=`${number(data.total)} intervals${recording.level==='full'?((data.max-data.min)/span<4?' · DocId arrows at 4×':data.flow_dense?' · Zoom in for DocId arrows':' · '+(data.flows||[]).length+' reply arrows'):''}`;
  $('#timeline-range').textContent=duration(v.start)+' – '+duration(v.end)+' · '+((data.max-data.min)/span).toFixed(1)+'×';
}
async function selectTimelineItem(item){
  if(item.count>1){const span=Math.max(1,Math.min((timelineView.end-timelineView.start)/2,(item.end-item.start)*1.2));timelineWindow(Math.max(timelineView.start,item.start)-span*.1,span);return;}
  timelineView.selected=item;drawTimeline();
  if(item.cursor!==undefined){selectedNode=item.cursor;renderPlan();}
  const choice=++timelineChoice,run=response.id,box=$('#timeline-detail');box.textContent='Loading interval…';
  const payload=await intervalPayload(item,'selected');if(payload&&response?.id===run&&choice===timelineChoice)renderInterval(box,item,payload,false);

}
for(const selector of ['#track-mode','#execution-only'])$(selector).oninput=()=>renderTimeline();
$('#zoom').oninput=()=>{const v=timelineView;if(v?.data){const span=(v.data.max-v.data.min)/2**Number($('#zoom').value);timelineWindow((v.start+v.end-span)/2,span);}};
$('#timeline-fit').onclick=()=>{const v=timelineView;if(v?.data)timelineWindow(v.data.min,v.data.max-v.data.min);};
async function renderEvents(){pageRequests.get('event-detail')?.abort();const body=$('#events-body');if(!recording)return;body.replaceChildren();
  const params={page:eventPage,q:$('#event-filter').value};if(nodeFilter!==null)params.cursor=nodeFilter;
  const data=await runData('events','events',params);if(!data)return;eventPage=data.page;
  $('#event-pager')?.remove();const paging=pager(data.total,data.page,data.size,'Events',page=>{eventPage=page;$('#event-detail').textContent='';renderEvents();});paging.node.id='event-pager';$('.event-controls').after(paging.node);
  $('#event-page-label').textContent=number(data.total)+' matching events';$('#clear-node-filter').hidden=nodeFilter===null;$('#clear-node-filter').textContent='Cursor '+nodeFilter+' ×';
  $('#event-description').textContent='';
  for(const record of data.items){const row=el('tr',{tabindex:0,role:'button','aria-label':'Event '+record.sequence});row.append(el('td',{},String(record.sequence)),el('td',{},duration(Number(record.timestamp_ns))),el('td',{},record.event),el('td',{},(record.thread_name||record.thread_id)+' / '+record.context));const select=()=>showRecord('event-detail',record.sequence,$('#event-detail'));row.onclick=select;row.onkeydown=e=>{if(e.key==='Enter')select();};body.append(row);}
}
$('#event-filter').oninput=debounce(()=>{eventPage=0;renderEvents();});$('#clear-node-filter').onclick=()=>{nodeFilter=null;renderEvents();};$('#previous-events').onclick=()=>{eventPage--;renderEvents();};$('#next-events').onclick=()=>{eventPage++;renderEvents();};
$('#download').onclick=()=>{if(response){const link=el('a',{href:'/api/runs/'+encodeURIComponent(response.id)+'/export',download:'query-trace.json'});link.click();}};
let resizeTimer;window.addEventListener('resize',()=>{clearTimeout(resizeTimer);resizeTimer=setTimeout(()=>{if(activeTab==='plan')renderTimeline();},150);});
async function init(){loadHistory();let saved;try{saved=localStorage.getItem('query-lab-script');}catch{}setScript(saved||samples.intersection);updateLevel();tab('plan');try{const res=await fetch('/api/playground');if(!res.ok)throw Error('Index information unavailable');const info=await res.json();$('#corpus-count').textContent=number(info.documents)+' articles · '+({'enwiki':'English Wikipedia','frwiki':'French Wikipedia','enwiki+frwiki':'English + French Wikipedia','simplewiki':'Simple English Wikipedia'}[info.wiki]||'local corpus')+(info.auxiliary?.ready?' · auxiliary lists ready ('+info.auxiliary.prepared.length+')':' · auxiliary lists disabled');const fields=$('#field-list');info.fields.forEach(field=>{const row=el('div',{class:'field-row'});row.append(el('code',{},field.name.toUpperCase()),el('span',{},number(field.terms)+' terms'));fields.append(row);});await runQuery();}catch(error){notice(error.message,true);$('#corpus-count').textContent='Index unavailable';}}
init();

// Storage is attached to the selected Load node, not a separate global view.
function renderStorage(){
  pageRequests.get('storage')?.abort();pageRequests.get('storage-detail')?.abort();
  const box=$('#storage-detail');box.replaceChildren();
  box.hidden=selectedNode===null||response?.plan?.nodes[selectedNode]?.operation.operator!=='load';
  if(box.hidden)return;
  const op=response.plan.nodes[selectedNode].operation;
  const heading=el('div',{class:'storage-heading'});
  heading.append(el('h3',{},'Posting data · '+op.field+' / '+op.term),el('span',{class:'tag'},'TRACE OBSERVATIONS'));
  box.append(heading,el('p',{class:'subtle'},'Distinct DocIds returned by this Load node. IDs are sorted here; their positions within storage blocks are not recorded.'));
  if(recording.level==='profile'){
    box.append(el('p',{class:'storage-unknown'},'Profile does not record posting metadata or cursor replies. Run with Trace or Full to inspect this list.'));
    return;
  }
  if(!response.trace_complete)box.append(el('p',{class:'storage-unknown'},'Incomplete recording: missing events may hide metadata or document observations.'));
  const max=Number(recording.last_sequence||0);
  const controls=el('label',{class:'storage-controls'},'Observe through event ');
  const range=el('input',{type:'range',min:0,max,value:max,step:1,'aria-label':'Storage observation event'});
  const position=el('output',{},String(max));controls.append(range,position);
  const content=el('div'),detail=el('pre',{class:'detail-box'},'Select a DocId to inspect its first recorded reply.');
  const filter=el('input',{type:'search',placeholder:'Filter observed DocIds','aria-label':'Filter observed DocIds'});
  box.append(controls,filter,content,detail);
  let storagePage=0;
  async function draw(){
    position.textContent=range.value;content.replaceChildren();detail.textContent='Select a DocId to inspect its first recorded reply.';
    const data=await runData('storage','storage',{physical:response.plan.nodes[selectedNode].physical,cursor:selectedNode,through:range.value,page:storagePage,q:filter.value});if(!data||!content.isConnected)return;
    const facts=el('div',{class:'storage-facts'});
    for(const [label,value] of [['List documents',data.metadata?String(data.metadata.docs):'Not recorded yet'],['Storage blocks',data.metadata?String(data.metadata.blocks):'Not recorded yet'],['Observed unique IDs',String(data.observed)],['Unobserved IDs',data.unseen===null?'Unknown':String(data.unseen)]]){
      const item=el('div');item.append(el('span',{},label),el('strong',{},value));facts.append(item);
    }
    content.append(facts);
    const total=data.metadata?BigInt(data.metadata.docs):null;
    const pct=total&&total>0n?Number(BigInt(data.observed)*10000n/total)/100:0;
    const coverage=el('div',{class:'storage-coverage','aria-label':pct+' percent of list IDs observed'});
    coverage.append(el('div',{style:'width:'+Math.min(100,pct)+'%'}));content.append(coverage);
    content.append(el('p',{class:'subtle'},'Purple: observed IDs · hatched: unobserved. This is coverage by count, not a byte or block map.'));
    if(data.omitted)content.append(el('p',{class:'storage-unknown'},data.omitted+' returned batch entries had omitted buffers. Full tracing records their IDs.'));

    const grid=el('div',{class:'storage-docs'});
    const paging=pager(data.total,data.page,data.size,'Observed IDs',page=>{storagePage=page;draw();});storagePage=paging.page;content.append(paging.node);
    for(const doc of data.items){
      const chip=el('button',{class:'storage-doc',title:'First observed at event '+doc.sequence},doc.id);
      chip.onclick=()=>{grid.querySelectorAll('.selected').forEach(n=>n.classList.remove('selected'));chip.classList.add('selected');showRecord('storage-detail',doc.sequence,detail,{doc_id:doc.id,first_observed_event:doc.sequence,cursor:doc.cursor});};grid.append(chip);
    }
    content.append(grid);
    if(!data.items.length)content.append(el('p',{class:'subtle'},filter.value?'No observed IDs match.':'No document IDs observed at this point. Unread data is unknown.'));

    content.append(el('p',{class:'storage-unknown'},'Block boundaries, file offsets, encoding, and raw bytes are not present in this trace. A cursor reply is not evidence of a disk read.'));
  }
  range.oninput=debounce(()=>{storagePage=0;draw();});filter.oninput=debounce(()=>{storagePage=0;draw();});draw();
}

function pager(total,requested,size,label,change){
  const pages=Math.max(1,Math.ceil(total/size)),page=Math.max(0,Math.min(requested,pages-1));
  const node=el('nav',{class:'pagination','aria-label':label+' pagination'});
  const button=(text,target,disabled)=>{const b=el('button',{class:'secondary small'},text);b.disabled=disabled;b.onclick=()=>change(target);return b;};
  node.append(el('span',{class:'subtle'},total?`${number(page*size+1)}–${number(Math.min(total,(page+1)*size))} of ${number(total)}`:'No items'));
  node.append(button('First',0,page===0),button('Previous',page-1,page===0));
  const input=el('input',{type:'number',min:1,max:pages,value:page+1,'aria-label':label+' page'});
  input.onchange=()=>{const value=Number(input.value);if(Number.isInteger(value)&&value>=1&&value<=pages)change(value-1);else input.value=page+1;};input.onkeydown=event=>{if(event.key==='Enter'){event.preventDefault();input.onchange();}};
  const pageLabel=el('label',{},'Page ');pageLabel.append(input,document.createTextNode(' / '+number(pages)));node.append(pageLabel,button('Next',page+1,page===pages-1),button('Last',pages-1,page===pages-1));
  return {node,page};
}

function debounce(fn){let timer;return()=>{clearTimeout(timer);timer=setTimeout(fn,180);};}
