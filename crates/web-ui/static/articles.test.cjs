// Minimal DOM harness for inspector rendering, without a running index.
const {test}=require('node:test');
const assert=require('node:assert/strict');
const fs=require('node:fs'), vm=require('node:vm');
const source=fs.readFileSync(__dirname+'/articles.js','utf8');
function node(tag='div', text='', cls=''){
  return {tag,textContent:text,className:cls,children:[],style:{},hidden:false,events:{},
    append(...rows){this.children.push(...rows);},
    replaceChildren(...rows){this.children=rows;},
    addEventListener(name,fn){this.events[name]=fn;},
    querySelector(name){return this.children.find(c=>c.tag===name);},
    get lastElementChild(){return this.children.at(-1);},
    scrollIntoView(){this.scrolled=true;},
  };
}
function harness() {
  const nodes=new Map();
  const get=id=>{if(!nodes.has(id))nodes.set(id,node());return nodes.get(id);};
  const context=vm.createContext({document:{createElement:tag=>node(tag)},
    get, element:node, format:new Intl.NumberFormat('en-US'), inspection:undefined,data:undefined});
  vm.runInContext(source.slice(source.indexOf('const metric ='),source.indexOf('function render()')),context);
  return {context,get};
}
function fixture() {
  const mk=(id,lexical,rank,final)=>({l1:{id, title:'Article '+id, wiki:'enwiki',score:lexical},l1_rank:id,l2_rank:rank,l2_score:rank===1?3:2,l2_margin:rank===1?3:2,l2_features:[lexical,lexical/8],final_rank:final});
  return {
    query:'Rose rose',tokens:['rose','rose'],terms:[{term:'rose',df:12,idf:1.2,payload_bytes:71,source:'full'}],
    quorum:{minimum:1,policy:'adaptive',input:{names:['words'],values:[1]},evaluation:{raw_fraction:.7,offset:-.33,adjusted_fraction:.37,unrounded_count:.37,minimum:1}},
    lexical_ranking:'early',candidate_budget:50,retained:2,l2_weights:[0,1],l2_feature_names:['l1_score','l1_relative'],
    stages:[{name:'Lookup',start_ms:0,end_ms:2},{name:'L1',start_ms:2,end_ms:8},{name:'L2',start_ms:8,end_ms:10}],
    candidates:[mk(1,8,2,null),mk(2,5,1,1)],candidate_cap:50,blocks:null
  };
}
test('inspector renders real-shaped trace, reorders candidate rows, exposes selected feature values',()=>{
  const {context,get}=harness();
  context.inspection=fixture();
  context.data={hits:[{}],stats:{total_ms:10,postings:12,scored:11,pruned:4,forward_checked:0,forward_reads:0}};
  vm.runInContext('renderPipeline()',context);
  assert.equal(get('pipeline-inspector').hidden,false);
  assert.equal(get('inspect-flow').children.length,5);
  assert.equal(get('inspect-query').lastElementChild.children.length,2);
  assert.equal(get('inspect-timeline').children[1].children[1].children[0].style.width,'60%');
  const tbody=get('inspect-candidates').children[1];
  assert.equal(tbody.children[0].children[0].textContent,'1');
  const button=tbody.children[0].children[3].children[0].children[0];
  button.events.click();
  assert.equal(get('candidate-feature-details').hidden,false);
  assert.equal(get('candidate-features').children[0].children[1].textContent,'8');
  get('inspect-order').value='l2';
  vm.runInContext('renderCandidates()',context);
  assert.equal(get('inspect-candidates').children[1].children[0].children[0].textContent,'2');
});
test('fixed lexical-only run omits learned inputs and features; normal searches hide the panel',()=>{
  const {context,get}=harness();
  const t=fixture();
  t.quorum={minimum:1,policy:'fixed',input:null,evaluation:null};
  t.l2_weights=null;
  t.retained=0;
  t.candidates=[];
  context.inspection=t;
  context.data={hits:[],stats:{total_ms:10,postings:0,scored:0,pruned:0,forward_checked:0,forward_reads:0}};
  vm.runInContext('renderPipeline()',context);
  assert.equal(get('gate-input-details').hidden,true);
  assert.equal(get('inspect-order').disabled,true);
  assert.equal(get('candidate-feature-details').hidden,true);
  assert.equal(get('inspect-candidates').children[1].children[0].children[0].textContent,'No eligible candidates.');
  context.inspection=undefined;
  vm.runInContext('renderPipeline()',context);
  assert.equal(get('pipeline-inspector').hidden,true);
});

test('Boolean inspector exposes OR clauses, threshold, and conservative unresolved status',()=>{
  const {context,get}=harness();
  const t=fixture();t.quorum={minimum:1,policy:'boolean',input:null,evaluation:null};
  context.inspection=t;
  const b={mode:'upper',threshold:.04,clauses:[{any:1,absent:0,title:0,no_title:0,certified:false}],clause_limit:32,unresolved_clauses:1,exact_formula:false,compile_ms:0.1,union_rows:12,admitted_rows:11};
  context.data={hits:[{}],stats:{total_ms:10,postings:12,scored:11,pruned:4,forward_checked:0,forward_reads:0,boolean:b}};
  vm.runInContext('renderPipeline()',context);
  const rows=get('inspect-quorum').children;
  assert.match(rows[0].textContent,/Coverage score/);
  assert.match(rows[2].textContent,/conservatively/);
  assert.match(rows[3].children[1].children[0].children[1].textContent,/rose/);
});

test('native threshold formula displays weighted Boolean expansion and exact fallback',()=>{
  const {context,get}=harness();
  const t=fixture();t.quorum={minimum:1,policy:'boolean_native',input:null,evaluation:null};
  context.inspection=t;
  const b={mode:'native_upper',threshold:.04,clauses:[],native_clauses:[{tests:[{feature:'title_idf_fraction',threshold:.3,greater:true}],certified:true}],native_atoms:1,weighted_boolean_atoms:1,weighted_subclauses:3,weighted_scalar_atoms:0,clause_limit:32,unresolved_clauses:0,exact_formula:true,compile_ms:.1,union_rows:12,admitted_rows:9};
  context.data={hits:[{}],stats:{total_ms:10,postings:12,scored:9,pruned:4,forward_checked:0,forward_reads:0,boolean:b}};
  vm.runInContext('renderPipeline()',context);
  const rows=get('inspect-quorum').children;
  assert.match(rows[3].children[1].children[0].children[1].textContent,/title idf fraction > 0.3/);
  assert.match(rows[4].textContent,/3 Boolean subclauses/);
});
