import {test} from "node:test";
import assert from "node:assert/strict";
import {requests} from "./requests.js";

function testBridge(){
  const messages=[],jobs=new Map();
  let key=0;
  const clock={
    setTimeout(fn,ms){jobs.set(++key,{fn,ms});return key},
    clearTimeout(k){jobs.delete(k)},
  };
  const api=requests(entry=>messages.push(entry),clock);
  function expire(id){const {fn}=jobs.get(id);jobs.delete(id);fn()}
  return {api,messages,jobs,expire,clock};
}

test("only a timed-out plugin request cancels its own id, never resubmits",async()=>{
  const {api,messages,jobs,expire}=testBridge();
  const a=api.request("work",[1]),b=api.request("work",[2]);
  assert.equal(jobs.get(1).ms,110_000);
  expire(1);
  api.reply({id:1,result:"late"});
  api.reply({id:2,result:"ok"});
  await assert.rejects(a,/Check the result/);
  assert.equal(await b,"ok");
  assert.deepEqual(messages,[{type:"call",id:1,method:"work",args:[1]},
    {type:"call",id:2,method:"work",args:[2]},{type:"cancel",id:1}]);
  assert.equal(jobs.size,0);
});

test("service timeouts don't cancel unrelated calls or consume another id",async()=>{
  const {api,messages,jobs,expire}=testBridge();
  const task=api.request("get_info",{},"service");
  assert.equal(jobs.get(1).ms,30_000);
  expire(1);
  await assert.rejects(task,/Service request/);
  const call=api.request("work",[]);
  assert.equal(messages[1].id,2);
  api.reply({id:2,error:"Denied"});
  await assert.rejects(call,/Denied/);
  assert.equal(messages.length,2);
  assert.equal(jobs.size,0);
});

test("late clock callbacks cannot cancel an answered or disposed request", async()=>{
  const {api,messages,jobs}=testBridge();
  const result=api.request("work",[]);
  const answered=jobs.get(1).fn;
  api.reply({id:1,result:4});
  answered();
  assert.equal(await result,4);
  const interrupted=api.request("work",[]);
  const disposed=jobs.get(2).fn;
  api.dispose();api.dispose();disposed();
  await assert.rejects(interrupted,/session closed/);
  await assert.rejects(api.request("work",[]),/unavailable/);
  assert.equal(jobs.size,0);
  assert.equal(messages.length,2);
});

test("never accept a channel override, release failed posts, and cap outstanding work",async()=>{
  const {api,messages,clock,jobs}=testBridge();
  for(const method of ["_private","x.y",{},null])await assert.rejects(api.request(method,[]));
  await assert.rejects(api.request("work",[],"cancel"));
  const broken=requests(()=>{throw new Error("closed")},clock);
  await assert.rejects(broken.request("work",[]),/closed/);
  assert.equal(jobs.size,0);
  const full=Array.from({length:64},()=>api.request("work",[]));
  await assert.rejects(api.request("work",[]),/unavailable/);
  assert.equal(messages.length,64);
  api.dispose();
  await Promise.all(full.map(task=>assert.rejects(task,/session closed/)));
  assert.equal(jobs.size,0);
});

// P02b.05: synthetic replies only. The real renderer queue is under test, not
// Armada's own capability probe or the UI's refresh-rate row.
test("P02b.05 keeps typed device-config, missing and malformed values distinct",async()=>{
  for(const result of [
    {panelCalibrationSupported:true,chargingFanSupported:false},
    {panelCalibrationSupported:false},
    {},
    null,
    {panelCalibrationSupported:"true"},
  ]){
    const {api,messages,jobs}=testBridge();
    const task=api.request("get_device_config",[]);
    assert.deepEqual(messages,[{type:"call",id:1,method:"get_device_config",args:[]}]);
    api.reply(JSON.parse(JSON.stringify({id:1,result})));
    assert.deepEqual(await task,result);
    assert.equal(jobs.size,0);
  }
});

test("P02b.05 an explicit device-config failure never becomes a result",async()=>{
  for(const error of ["Plugin call failed","Confirmation timed out"]){
    const {api,messages,jobs}=testBridge();
    const task=api.request("get_device_config",[]);
    const rejected=assert.rejects(task,{message:error});
    api.reply({id:messages[0].id,error});
    api.reply({id:messages[0].id,result:{panelCalibrationSupported:true}});
    await rejected;
    assert.equal(messages.length,1);
    assert.equal(jobs.size,0);
  }
});

test("P02b.05 other request IDs and late replies don't fill a missing device config",async()=>{
  const {api,messages,jobs,expire}=testBridge();
  const initial=api.request("get_initial_config",[]);
  const device=api.request("get_device_config",[]);
  const rejected=assert.rejects(device,/Decky request timed out/);
  const {id:initialId}=messages[0],{id:deviceId}=messages[1];
  api.reply({id:initialId,result:{}});
  api.reply({id:999,result:{panelCalibrationSupported:true}});
  assert.deepEqual(await initial,{});
  assert.equal(jobs.size,1);
  expire(deviceId);
  api.reply({id:deviceId,result:{panelCalibrationSupported:true}});
  await rejected;
  assert.deepEqual(messages,[
    {type:"call",id:1,method:"get_initial_config",args:[]},
    {type:"call",id:2,method:"get_device_config",args:[]},
    {type:"cancel",id:2},
  ]);
  assert.equal(jobs.size,0);
});
