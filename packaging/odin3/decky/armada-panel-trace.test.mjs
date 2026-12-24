import {test} from "node:test";
import assert from "node:assert/strict";
import {armadaPanelTrace,reportArmadaDeviceResult} from "./armada-panel-trace.js";
import {requests} from "./requests.js";

function ConfigSection(){}
function PanelCalibration(){}
function ButtonRow(){}
let childCalls=0;
const deviceChild=device=>{
  childCalls++;
  // This is the reviewed selector shape. The probe must NEVER call it.
  return device.panelCalibrationSupported && SP_JSX.jsx(PanelCalibration, {supported: device.panelCalibrationSupported});
};
const buttonProps={layout:"below",bottomSeparator:"none",label:"刷新率",onClick(){throw Error("no click")}};
function setup() {
  const records=[],calls=[];
  const probe=armadaPanelTrace((id,kind)=>records.push([id,kind]));
  const runtime={jsx(type,props,key){const el={type,props,key}; calls.push(el); return el},
    jsxs(type,props,key){const el={type,props,key}; calls.push(el); return el}};
  const wrapped=probe.wrap(runtime);
  const gate=loaded=>wrapped.jsx(ConfigSection,{loaded,state:{secret:"not exported"},children:deviceChild});
  const panel=supported=>wrapped.jsx(PanelCalibration,{supported});
  const row=(props=buttonProps)=>wrapped.jsx(ButtonRow,props);
  return {probe,records,wrapped,calls,gate,panel,row};
}
function layout({labelText="刷新率",hidden=false,button=true,duplicate=false,visible=true}={}){
  const container={querySelectorAll:()=>duplicate?[label,label]:[label],contains:node=>node===field,
    parentElement:null,getAttribute:()=>null};
  const field={parentElement:container,getClientRects:()=>visible?[{}]:[],
    getAttribute:k=>k==="data-separator"?"none":null,querySelector:k=>k===".dfl-control"?{
      querySelector:k=>k==="button"&&button?{}:null
    }:null};
  const label={textContent:labelText,parentElement:field,hidden,
    getAttribute:()=>null,closest:k=>k===".dfl-field"?field:null,getClientRects:()=>[{}]};
  return {container,styleFor:()=>({display:"block",visibility:"visible"})};
}
const initialize=(s,id=1)=>{s.probe.begin(id,true,true);s.probe.settle(id,"true")};

test("real JSX result is unchanged and only reviewed ConfigSection/PanelCalibration/ButtonRow emit fixed categories",()=>{
  const s=setup();
  s.gate(false);assert.deepEqual(s.records,[]);
  initialize(s);
  const gate=s.gate(false);
  assert.equal(gate,s.calls.at(-1));
  assert.equal(gate.props.children,deviceChild);
  assert.equal(gate.props.state.secret,"not exported");
  s.gate(true);s.gate(true);s.panel(true);s.row();
  assert.equal(childCalls,0);
  assert.deepEqual(s.records,[[1,"loaded-false"],[1,"loaded-true"],[1,"panel-true"],[1,"row-built"]]);
  assert.equal(s.calls.at(-1).props,buttonProps);
});
test("unreviewed ConfigSection, row label and unknown component are not evidence",()=>{
  const s=setup();initialize(s);
  s.wrapped.jsx(ConfigSection,{loaded:true,children:()=>null});
  s.wrapped.jsx(function Another(){},{supported:true});
  s.panel(true);s.row();assert.deepEqual(s.records,[]);
  s.gate(true);s.panel(false);s.row();
  assert.deepEqual(s.records,[[1,"loaded-true"],[1,"panel-false"]]);
  s.panel(true);s.row({...buttonProps,label:"user private"});s.row({...buttonProps,layout:"inline"});
  assert.deepEqual(s.records,[[1,"loaded-true"],[1,"panel-false"],[1,"panel-true"]]);
});
test("fixed positive DOM proof only after actual row construction; hidden/missing/ambiguous DOM is not a negative claim",()=>{
  const s=setup();initialize(s);
  const scan=options=>{const d=layout(options);s.probe.observeDom(d.container,d.styleFor)};
  scan();assert.deepEqual(s.records,[]);
  s.gate(true);s.panel(true);s.row();
  for(const options of [{hidden:true},{labelText:"unreviewed"},{button:false},{duplicate:true},{visible:false}])scan(options);
  assert.deepEqual(s.records,[[1,"loaded-true"],[1,"panel-true"],[1,"row-built"]]);
  scan();scan();
  assert.equal(s.records.at(-1)[1],"row-layout-present");
  assert.equal(s.records.length,4);
});
test("stale, overlapping, wrong-form, nontrue and over-cap reply attempts never produce UI evidence",()=>{
  for(const scenario of [
    p=>{p.begin(1,true,true);p.begin(2,true,true);p.settle(1,"true");p.settle(2,"true")},
    p=>{p.begin(2,true,true);p.settle(1,"true")},
    p=>{p.begin(1,false,true);p.settle(1,"true")},
    p=>{p.begin(1,true,true);p.settle(1,"false")},
    p=>{p.begin(1,true,true);p.settle(1,"true");p.begin(17,true,false)},
    p=>{p.begin(1,true,true);p.settle(1,"true");p.dispose()},
    p=>{p.begin(1,true,true);p.settle(1,"true");p.invalidate()},
    p=>{p.begin(1,true,true);p.invalidate();p.begin(2,true,true);p.settle(1,"true");p.settle(2,"true")},
  ]){
    const s=setup();scenario(s.probe);s.gate(true);s.panel(true);s.row();
    assert.deepEqual(s.records,[]);
  }
});
test("production request queue arms only exact owned no-arg diagnostic before settlement without altering replies",async()=>{
  const s=setup(),wire=[];
  const api=requests(msg=>wire.push(msg),{setTimeout(){return 1},clearTimeout(){}});
  api.requireTypedArmadaPanelSupport();
  api.setDeviceConfigObserver((id,kind)=>s.probe.settle(id,kind),
    (id,exact,tracked)=>s.probe.begin(id,exact,tracked));
  const wrong=api.request("get_device_config",[1]);
  api.reply({id:wire.at(-1).id,result:{panelCalibrationSupported:true}});
  assert.deepEqual(await wrong,{panelCalibrationSupported:true});
  s.gate(true);assert.deepEqual(s.records,[]);
  const pending=api.request("get_device_config",[]);
  const id=wire.at(-1).id;
  s.gate(true);assert.deepEqual(s.records,[]);
  const data={panelCalibrationSupported:true,synthetic:"untouched"};
  api.reply({id,result:data});
  assert.equal(await pending,data);
  s.gate(true);s.panel(true);s.row();
  assert.deepEqual(s.records,[[id,"loaded-true"],[id,"panel-true"],[id,"row-built"]]);
  assert.deepEqual(wire,[{type:"call",id:1,method:"get_device_config",args:[1]},
    {type:"call",id:2,method:"get_device_config",args:[]}]);
  api.dispose();s.probe.dispose();
});
test("diagnostic sink and native JSX errors do not alter normal semantics",()=>{
  const probe=armadaPanelTrace(()=>{throw Error("diagnostic")});
  const err=new Error("jsx failed");
  const p=probe.wrap({jsx(type,props){return {type,props}},jsxs(){throw err}});
  probe.begin(1,true,true);probe.settle(1,"true");
  const props={loaded:true,children:deviceChild};
  assert.equal(p.jsx(ConfigSection,props).props,props);
  assert.throws(()=>p.jsxs(),e=>e===err);
});


test("failed getter post or failed diagnostic warning retires just that QA attempt",async()=>{
  for(const {failCall,failWarning} of [
    {failCall:true,failWarning:false},
    {failCall:false,failWarning:true},
    {failCall:true,failWarning:true},
  ]){
    const s=setup(),wire=[],warnings=[];
    const failedPost=new Error("synthetic private post error");
    const api=requests(msg=>{
      wire.push(msg);
      if(failCall&&msg.id===1)throw failedPost;
    },{setTimeout(){return 1},clearTimeout(){}});
    api.requireTypedArmadaPanelSupport();
    api.setDeviceConfigObserver((id,kind)=>reportArmadaDeviceResult(msg=>{
      if(failWarning&&msg.id===1)throw Error("synthetic warning post failure");
      warnings.push(msg);
    },s.probe,id,kind),(id,exact,tracked)=>s.probe.begin(id,exact,tracked));
    try{
      const first=api.request("get_device_config",[]);
      if(failCall){
        await assert.rejects(first,error=>error===failedPost);
      }else{
        const data={panelCalibrationSupported:true};
        api.reply({id:1,result:data});
        assert.equal(await first,data);
      }
      s.gate(true);s.panel(true);s.row();
      assert.deepEqual(s.records,[]);
      // Only the fixture requests again; no retries or replay in the queue.
      const second=api.request("get_device_config",[]);
      api.reply({id:1,result:{panelCalibrationSupported:true}});
      s.gate(true);assert.deepEqual(s.records,[]);
      const data={panelCalibrationSupported:true,synthetic:"keep reply unchanged"};
      api.reply({id:2,result:data});
      assert.equal(await second,data);
      s.gate(true);s.panel(true);s.row();
      assert.deepEqual(s.records,[[2,"loaded-true"],[2,"panel-true"],[2,"row-built"]]);
      const receipt=(id,kind)=>({type:"warning",code:"qa_armada_device_result",id,class:kind});
      assert.deepEqual(warnings,failWarning?[receipt(2,"true")]:[receipt(1,"error"),receipt(2,"true")]);
      assert.deepEqual(wire,[1,2].map(id=>({type:"call",id,method:"get_device_config",args:[]})));
    }finally{api.dispose();s.probe.dispose()}
  }
});

test("a sender that settles synchronously and then throws does not duplicate its QA receipt",async()=>{
  const s=setup(),warnings=[];
  const data={panelCalibrationSupported:true};
  const api=requests(msg=>{
    api.reply({id:msg.id,result:data});
    throw Error("synthetic post exception after settlement");
  },{setTimeout(){return 1},clearTimeout(){}});
  api.requireTypedArmadaPanelSupport();
  api.setDeviceConfigObserver((id,kind)=>reportArmadaDeviceResult(msg=>warnings.push(msg),s.probe,id,kind),
    (id,exact,tracked)=>s.probe.begin(id,exact,tracked));
  try{
    assert.equal(await api.request("get_device_config",[]),data);
    s.gate(true);
    assert.deepEqual(s.records,[[1,"loaded-true"]]);
    assert.deepEqual(warnings,[{type:"warning",code:"qa_armada_device_result",id:1,class:"true"}]);
  }finally{api.dispose();s.probe.dispose()}
});

test("a regressed Armada support gate cannot attach old row evidence to later layout",()=>{
  for(const regress of [s=>s.gate(false),s=>s.gate(undefined),s=>s.panel(false),s=>s.panel("false")]){
    const s=setup();
    initialize(s);
    s.gate(true);s.panel(true);s.row();
    regress(s);
    const old=layout();
    s.probe.observeDom(old.container,old.styleFor);
    s.gate(true);s.panel(true);s.row();
    s.probe.observeDom(old.container,old.styleFor);
    assert.equal(s.records.some(([,kind])=>kind==="row-layout-present"),false);
    initialize(s,2);
    s.gate(true);s.panel(true);s.row();
    s.probe.observeDom(old.container,old.styleFor);
    assert.deepEqual(s.records.at(-1),[2,"row-layout-present"]);
  }
});
