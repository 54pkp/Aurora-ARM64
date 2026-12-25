"""Offline SW08 tests: raw native shape, no device/socket/file mutations."""
import copy
import json
import os
import stat
import struct
import unittest
from unittest import mock

import sway_overlay_gate as s


def meta_for(overlay="osk", *, run="test-run", case="G11.01", event="osk-1", identity=None):
    return {"run":run,"case":case,"event":event,"overlay":overlay,
            "identity":identity or {"boot_id":"c2c2c2c2-a1a1-4321-a123-123456789aba",
                                   "sway_pid":61791,"sway_starttime":12345,"session":"synthetic"},
            "target":{"app_id":2147483681,"con_id":91,"pid":202,"starttime":900,
                      "aurora_pid":101,"aurora_starttime":800,"uid":1000,
                      "launch_receipt_sha256":"1"*64}}


def stamp(pid,start,state="S"):
    return f"{pid} (fixture game) {state} "+("0 "*18)+str(start)


def proc(meta):
    i=meta["identity"];t=meta["target"]
    return {"boot_raw":i["boot_id"]+"\n",
            "sway":{"pid":i["sway_pid"],"uid":1000,"stat":stamp(i["sway_pid"],i["sway_starttime"])},
            "aurora":{"pid":t["aurora_pid"],"uid":1000,"stat":stamp(t["aurora_pid"],t["aurora_starttime"])},
            "target":{"pid":t["pid"],"uid":1000,"stat":stamp(t["pid"],t["starttime"]),
                      "comm":"agy-fixture.exe\n","cgroup":
                      f"0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-aurora-game{t['app_id']}-{t['aurora_pid']}.scope/runtime\n"}}


def raw(obj):
    return json.dumps(obj,ensure_ascii=False,indent=1).encode("utf-8")


def state(meta, mapped, mtime, inode):
    screen,modal=s.MAP[meta["overlay"]] if mapped else ("Game",None)
    return {"blob":s.raw_blob(raw({"screen":screen,"modal":modal,
                    **({"osk_trigger":"manual_toggle"} if screen=="InGameKeyboard" else {}),
                    "running_game":{"app_id":meta["target"]["app_id"],"name":"fixture"}}),s.MAX_STATE),
            "dev":5,"inode":inode,"mtime_ns":mtime}


def tree_for(meta):
    t=meta["target"]
    game={"id":t["con_id"],"pid":t["pid"],"type":"con","shell":"xwayland",
          "visible":True,"focused":False,"fullscreen_mode":0,"rect":dict(s.RECT),
          "window_properties":{"class":"fixture.exe"},"nodes":[],"floating_nodes":[]}
    launcher={"id":7,"pid":t["aurora_pid"],"type":"con","shell":"xdg_shell","visible":False,
              "focused":False,"app_id":"SteamInRust","rect":dict(s.RECT),"nodes":[],"floating_nodes":[]}
    return {"id":1,"type":"root","nodes":[{"id":2,"type":"output","name":"DSI-1","active":True,"current_workspace":"1",
            "nodes":[{"id":3,"type":"workspace","name":"1","layout":"stacked","output":"DSI-1",
                      "rect":dict(s.RECT),"nodes":[game,launcher],"floating_nodes":[]}]}]}


class MemoryReader:
    def __init__(self,meta,base=10_000_000_000):
        wall=1_700_000_000_000_000_000+base
        self.meta=meta;self.times=iter([(base,wall),(base+1000,wall+1000),(base+2000,wall+2000)])
        mapped=state(meta,True,wall+1100,90)
        self.states=iter([state(meta,False,wall-1000,89),mapped,copy.deepcopy(mapped)])
        self.tree_value=tree_for(meta)
        self.proof=proc(meta)
        self.tree_calls=0
    def now(self):
        return next(self.times)
    def state(self):
        return next(self.states)
    def procs(self,meta):
        return copy.deepcopy(self.proof)
    def tree(self,meta):
        self.tree_calls+=1
        return {"blob":s.raw_blob(raw(self.tree_value),s.MAX_TREE),
                "peer":{"pid":meta["identity"]["sway_pid"],"uid":1000}}


def packet_for(meta=None,base=10_000_000_000):
    meta=meta or meta_for();reader=MemoryReader(meta,base)
    before=s.begin_overlay(meta,reader=reader)
    result=s.capture_overlay(before,reader=reader)
    assert reader.tree_calls==1
    return result


def set_blob(packet,field,value):
    packet[field]["blob"]=s.raw_blob(raw(value),s.MAX_TREE if field=="tree" else s.MAX_STATE)


class RawOverlayGateTests(unittest.TestCase):
    def reject(self,mutate,reason,meta=None):
        packet=packet_for(meta)
        mutate(packet)
        with self.assertRaisesRegex(s.GateError,reason):
            s.verify_receipt(packet)
    def test_all_three_actual_mapped_screens_and_focusout(self):
        for overlay in s.MAP:
            with self.subTest(overlay=overlay):
                meta=meta_for(overlay)
                packet=packet_for(meta)
                result=s.verify_receipt(packet,expected=meta)
                self.assertEqual(result["status"],"OVERLAY_GEOMETRY_VERIFIED")
                self.assertEqual(result["window"]["rect"],s.RECT)
                self.assertFalse(result["window"]["focused"])
                self.assertFalse(result["product_pass"])
                self.assertEqual(result["tree_sha256"],s.digest(packet["tree"]["blob"]["raw"].encode()))
    def test_chat_is_not_the_game_keyboard_even_with_a_real_game_running(self):
        packet=packet_for(meta_for("osk",case="G11.02"))
        for key in ("state_before_tree","state_after_tree"):
            state=json.loads(packet[key]["blob"]["raw"])
            state.update(screen="Chat",modal="osk")
            set_blob(packet,key,state)
        with self.assertRaisesRegex(s.GateError,"overlay_not_mapped"):
            s.verify_receipt(packet)

    def test_closed_old_overlay_cannot_be_accepted_as_mapped(self):
        p=packet_for()
        raw_state={"screen":"Game","modal":None,"running_game":{"app_id":p["before"]["meta"]["target"]["app_id"]}}
        for field in ("state_before_tree","state_after_tree"):
            set_blob(p,field,raw_state)
        with self.assertRaisesRegex(s.GateError,"overlay_not_mapped"):
            s.verify_receipt(p)
    def test_spinner_and_wrong_appid_fail_closed(self):
        for change,reason in (({"modal":"launch_dialog"},"spinner"),
                              ({"osk_trigger":None},"unknown_osk_trigger"),
                              ({"running_game":None},"wrong_running"),
                              ({"running_game":{"app_id":999}},"wrong_running"),
                              ({"running_game":{"app_id":"2147483681"}},"wrong_running"),
                              ({"screen":"InGameQam","modal":"quick_access"},"overlay_not_mapped")):
            p=packet_for();v=json.loads(p["state_before_tree"]["blob"]["raw"]);v.update(change)
            for field in ("state_before_tree","state_after_tree"):set_blob(p,field,v)
            with self.subTest(change=change),self.assertRaisesRegex(s.GateError,reason):
                s.verify_receipt(p)
    def test_stale_previously_mapped_snapshot_cannot_be_reused(self):
        p=packet_for()
        p["before"]["state"]=copy.deepcopy(p["state_before_tree"])
        with self.assertRaisesRegex(s.GateError,"already_mapped"):
            s.verify_receipt(p)
        self.reject(lambda p:p["state_before_tree"].update(mtime_ns=1),"state_not_fresh")
        self.reject(lambda p:p["state_after_tree"].update(mtime_ns=1),"state_not_fresh")
        self.reject(lambda p:p.update(start_ns=p["before"]["sample_ns"]+s.MAX_OPEN_NS+1),"stale")
        self.reject(lambda p:p.update(end_ns=p["start_ns"]+s.MAX_CAPTURE_NS+1),"racing")
    def test_get_tree_rejects_half_screen_offsets_height_wrong_pid_or_hidden_target(self):
        for field,value,reason in (("rect",dict(s.RECT,width=960),"target_rect"),
                                   ("rect",dict(s.RECT,x=1),"target_rect"),
                                   ("rect",dict(s.RECT,y=1),"target_rect"),
                                   ("rect",dict(s.RECT,height=1079),"target_rect"),
                                   ("rect",dict(s.RECT,width=True),"target_rect"),
                                   ("visible",False,"target_not_visible"),
                                   ("pid",999,"wrong_target_window"),
                                   ("shell",None,"wrong_target_window"),
                                   ("window_properties",{"transient_for":8},"not_main_game"),
                                   ("app_id","SteamInRust","not_main_game")):
            with self.subTest(field=field,value=value):
                def mutate(p):
                    tree=json.loads(p["tree"]["blob"]["raw"]);tree["nodes"][0]["nodes"][0]["nodes"][0][field]=value
                    set_blob(p,"tree",tree)
                self.reject(mutate,reason)
    def test_workspace_wrong_layer_nested_split_duplicate_and_wrong_workspace(self):
        def alter(p,fn):
            tree=json.loads(p["tree"]["blob"]["raw"]);ws=tree["nodes"][0]["nodes"][0]
            fn(ws,tree)
            set_blob(p,"tree",tree)
        for fn,reason in ((lambda ws,t:ws.update(layout="stacking"),"workspace_not_stacking"),
                          (lambda ws,t:t["nodes"][0].update(current_workspace="2"),"workspace_hidden"),
                          (lambda ws,t:t["nodes"][0].update(active=False),"workspace_hidden"),
                          (lambda ws,t:ws.update(output="HDMI-A-1"),"workspace_hidden"),
                          (lambda ws,t:ws.update(layout="splith",nodes=[{"id":110+i,"type":"con","layout":"stacked","nodes":[c]} for i,c in enumerate(ws["nodes"])]),"workspace_not_stacking"),
                          (lambda ws,t:ws.update(layout="splith"),"workspace_not_stacking"),
                          (lambda ws,t:ws.update(layout="splitv"),"workspace_not_stacking"),
                          (lambda ws,t:ws.update(name="2"),"workspace_1_missing"),
                          (lambda ws,t:ws.update(visible=False),"workspace_hidden"),
                          (lambda ws,t:ws.update(rect=dict(s.RECT,width=960)),"workspace_rect"),
                          (lambda ws,t:ws["nodes"].append(copy.deepcopy(ws["nodes"][0])),"duplicate_container_id"),
                          (lambda ws,t:ws.update(nodes=[{"id":11,"type":"con","layout":"splith","nodes":ws["nodes"]}]),"nested_split"),
                          (lambda ws,t:ws.update(nodes=[ws["nodes"][1]]),"target_container_missing")):
            with self.subTest(reason=reason):
                self.reject(lambda p:alter(p,fn),reason)
    def test_visible_other_launcher_or_floating_window_cannot_mask_target(self):
        def change(p,mode):
            tree=json.loads(p["tree"]["blob"]["raw"]);ws=tree["nodes"][0]["nodes"][0]
            if mode=="launcher":
                ws["nodes"][1]["visible"]=True
            else:
                ws["floating_nodes"]=[{"id":99,"type":"floating_con","pid":444,"shell":"xdg_shell",
                                       "visible":True,"rect":{"x":200,"y":200,"width":400,"height":400}}]
            set_blob(p,"tree",tree)
        self.reject(lambda p:change(p,"launcher"),"competing_visible_window")
        self.reject(lambda p:change(p,"floating"),"visible_split")
    def test_true_target_exact_launch_scope_and_live_process(self):
        for field,value,reason in (("cgroup","0::/app.slice/app-aurora-game2147483682-101.scope\n","foreign_launch_scope"),
                                  ("cgroup","0::/app.slice/app-aurora-game2147483681-1010.scope\n","foreign_launch_scope"),
                                  ("cgroup","0::/app.slice/app-aurora-game2147483681-101.scope/../outside\n","cgroup"),
                                  ("cgroup","0::/foreign.scope/app-aurora-game2147483681-101.scope\n","foreign_launch_scope"),
                                  ("uid",99,"process_generation_drift"),
                                  ("stat",stamp(202,999),"process_generation_drift"),
                                  ("stat",stamp(202,900,"Z"),"proc_not_live"),
                                  ("comm","proton\n","not_game_process")):
            self.reject(lambda p:p["procs_after_tree"]["target"].update({field:value}),reason)
        self.reject(lambda p:p["procs_after_tree"]["sway"].update(stat=stamp(61791,2)),"process_generation_drift")
        self.reject(lambda p:p["procs_after_tree"].update(boot_raw="old"),"boot_drift")
        self.reject(lambda p:p["tree"]["peer"].update(pid=1),"sway_peer_mismatch")
    def test_raw_sha_and_duplicate_json_never_trusted(self):
        self.reject(lambda p:p["tree"]["blob"].update(raw='{}'),"raw_sha")
        def duplicate(p):
            text='{"screen":"Game","screen":"InGameKeyboard"}'
            p["state_before_tree"]["blob"]={"raw":text,"sha256":s.digest(text.encode())}
        self.reject(duplicate,"duplicate_json_key")
    def test_case_binding_order_and_unrelated_plans(self):
        self.assertFalse(s.case_family("G110.01"));self.assertFalse(s.case_family("N07.08"))
        self.assertTrue(s.case_family("P05b.02"));self.assertTrue(s.case_family("G11.01"))
        with self.assertRaisesRegex(s.GateError,"g11_osk_required"):
            s.check_expectations(["G11.01"],{"G11.01":[]})
        s.check_expectations(["P05b.03","unrelated"],{"P05b.03":[]})
        meta=meta_for()
        plan={"run":meta["run"],"identity":meta["identity"],
              "sw08_expectations":{meta["case"]:[{"id":meta["event"],"overlay":"osk"},{"id":"osk-2","overlay":"osk"}]}}
        s.check_expectations([meta["case"]],plan["sw08_expectations"])
        first=packet_for(meta);second=packet_for(dict(meta,event="osk-2"),base=20_000_000_000)
        s.verify_case(plan,meta["case"],[first,second])
        for receipts in ([first],[second,first],[first,first]):
            with self.subTest(receipts=len(receipts)),self.assertRaises(s.GateError):
                s.verify_case(plan,meta["case"],receipts)
        second["before"]["nonce"]=first["before"]["nonce"]
        with self.assertRaisesRegex(s.GateError,"replayed"):
            s.verify_case(plan,meta["case"],[first,second])
    def test_live_get_tree_entrypoint_fixed_opcode_and_peer_without_real_socket(self):
        meta=meta_for();payload=raw(tree_for(meta));wire=b"i3-ipc"+struct.pack("<II",len(payload),4)+payload
        class Fake:
            def __init__(self,pid):
                self.pid=pid;self.wire=wire;self.sent=[]
            def __enter__(self):return self
            def __exit__(self,*args):pass
            def settimeout(self,*args):pass
            def connect(self,path):self.path=path
            def getsockopt(self,*args):return struct.pack("3i",self.pid,1000,1000)
            def sendall(self,data):self.sent.append(data)
            def recv(self,n):part=self.wire[:n];self.wire=self.wire[n:];return part
        for pid,ok in ((61791,True),(22,False)):
            peer=Fake(pid)
            with mock.patch.object(s.os,"lstat",return_value=mock.Mock(st_mode=stat.S_IFSOCK,st_uid=1000)), \
                 mock.patch.object(s.socket,"socket",return_value=peer), \
                 mock.patch.object(s.socket,"AF_UNIX",1,create=True), \
                 mock.patch.object(s.socket,"SO_PEERCRED",17,create=True):
                # Reader constructor stays disabled on Windows; mocked local
                # socket factory exercises the exact code, never real I/O.
                reader=s.NativeReader.__new__(s.NativeReader)
                if ok:
                    out=reader.tree(meta)
                    self.assertEqual(out["blob"]["raw"].encode(),payload)
                    self.assertEqual(peer.sent,[b"i3-ipc"+struct.pack("<II",0,4)])
                    self.assertEqual(peer.path,"/run/user/1000/sway-ipc.1000.61791.sock")
                else:
                    with self.assertRaisesRegex(s.GateError,"sway_peer_mismatch"):reader.tree(meta)
                    self.assertEqual(peer.sent,[])
    def test_cli_native_refuses_windows_and_offline_verify(self):
        p=packet_for();meta=p["before"]["meta"]
        with mock.patch.object(s,"read_local_json",side_effect=[p,meta]), mock.patch("builtins.print") as out:
            self.assertEqual(s.main(["verify","--receipt","ignored","--expected","ignored"]),0)
            self.assertIn("OVERLAY_GEOMETRY_VERIFIED",out.call_args.args[0])
        if os.name!="posix":
            with mock.patch.object(s,"read_local_json",return_value=meta),mock.patch("builtins.print") as out:
                self.assertEqual(s.main(["begin","--expected","ignored"]),2)
                self.assertIn("native_odin_owner_only",out.call_args.args[0])


if __name__=="__main__":
    unittest.main()
