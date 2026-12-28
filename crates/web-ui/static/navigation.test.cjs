// Run with: node --test crates/web-ui/static/navigation.test.cjs
const {test}=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs');
const vm=require('node:vm');
const source=fs.readFileSync(__dirname+'/playground.js','utf8');
function node(){return {clientWidth:800,clientHeight:400,scrollTop:0,style:{},attrs:{},events:{},classList:{add(){},remove(){}},setAttribute(k,v){this.attrs[k]=v;},addEventListener(k,v){this.events[k]=v;},setPointerCapture(){},hasPointerCapture(){return false;},focus(){},replaceChildren(){},append(){},getBoundingClientRect(){return {left:0,top:0,width:800,height:400};}};}
test('plan drag pans without selecting a node, zoom anchors and fit resets',()=>{
 const nodes=new Map(),$=key=>{if(!nodes.has(key))nodes.set(key,node());return nodes.get(key);};
 const context=vm.createContext({$,Math});
 vm.runInContext(source.slice(source.indexOf('let graphView=null;'),source.indexOf('function renderPlan(')),context);
 context.canvas=node();vm.runInContext('graphNavigation(canvas,600,300)',context);
 const initial=context.canvas.attrs.viewBox;
 context.canvas.onpointerdown({button:0,clientX:100,clientY:100});
 context.canvas.onpointermove({pointerId:1,clientX:180,clientY:140});
 context.canvas.onpointerup({pointerId:1});
 assert.notEqual(context.canvas.attrs.viewBox,initial);
 let stopped=false;context.canvas.events.click({preventDefault(){},stopPropagation(){stopped=true;}});assert.equal(stopped,true);
 $('#graph-fit').onclick();assert.equal(context.canvas.attrs.viewBox,initial);
 const before=initial.split(' ').map(Number);$('#graph-in').onclick();const after=context.canvas.attrs.viewBox.split(' ').map(Number);
 assert.ok(after[2]<before[2]);assert.ok(Math.abs(before[0]+before[2]/2-after[0]-after[2]/2)<1e-8);
});
test('timeline drag pans a bounded viewport and cancels stale requests',async()=>{
 const nodes=new Map(),$=key=>{if(!nodes.has(key))nodes.set(key,node());return nodes.get(key);};
 $('#execution-only').checked=true;$('#track-mode').value='thread';
 let aborted=0;const canvas=node();
 const context=vm.createContext({clearTimelineHover(){},setCorrelatedCursor(){},hoverTimelineItem(){},$,Math,Number,recording:{},response:{id:'run'},el:()=>canvas,
   pageRequests:new Map([['timeline',{abort(){aborted++;}}]]),requestAnimationFrame:()=>1,cancelAnimationFrame(){},clearTimeout(){},setTimeout:()=>1,
   runData:async()=>({min:0,max:1000,start:0,end:1000,items:[],tracks:[],total:0})});
 vm.runInContext(source.slice(source.indexOf('let timelineView=null'),source.indexOf('async function renderEvents()')),context);
 vm.runInContext('drawTimeline=()=>{}',context);
 await vm.runInContext('renderTimeline()',context);
 vm.runInContext('timelineWindow(250,500);timelineView.chartWidth=500',context);
 canvas.onpointerdown({button:0,pointerId:1,clientX:100,clientY:100});
 canvas.onpointermove({clientX:200,clientY:100});canvas.onpointerup({pointerId:1,type:'pointerup'});
 assert.equal(vm.runInContext('timelineView.start',context),150);
 vm.runInContext('timelineWindow(-1000,500)',context);assert.equal(vm.runInContext('timelineView.start',context),0);
 vm.runInContext('timelineWindow(1000,500)',context);assert.equal(vm.runInContext('timelineView.end',context),1000);
 assert.ok(aborted>=3);
});

const semantic=vm.createContext({});
vm.runInContext(source.slice(source.indexOf('function describeInterval('),source.indexOf('function renderInterval(')),semantic);
const describe=(req,out)=>semantic.describeInterval(req,out);
test('seek summaries distinguish matches, misses, exhaustion, and pending suffixes',()=>{
 const result=describe({operation:'advance_batch',targets:[1,2,3,4]}, {completion:{status:'ready',value:3},after:[{result:'found',doc:1},{result:'not_found',doc:5},{result:'end'}, {result:'found',doc:999}]});
 assert.deepEqual(JSON.parse(JSON.stringify(result.sections.map(s=>s.items))),[['1','2','3','4'],['1'],['2 → next 5'],['3'],['4']]);
 assert.ok(!JSON.stringify(result).includes('999'));
 assert.ok(result.notes.some(s=>s.includes('unread')));
});
test('read summaries ignore stale slots and preserve lossless document IDs',()=>{
 const id='18446744073709551615';
 const result=describe({operation:'next_batch',before:[null,null]}, {completion:{status:'ready',value:1},after:[id,999]});
 assert.equal(result.sections[0].items[0],id);assert.equal(result.sections[0].items.length,1);
 const pending=describe({operation:'next_batch',before:[null]}, {completion:{status:'pending'},after:[999]});
 assert.equal(pending.sections.length,0);
 const omitted=describe({operation:'next_batch',before:{length:2}}, {completion:{status:'ready',value:2},after:{length:2}});
 assert.equal(omitted.sections.length,0);assert.ok(omitted.notes.some(s=>s.includes('omitted')));
});
