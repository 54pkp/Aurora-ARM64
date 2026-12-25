"""RE9 SW-08: read-only native overlay acquisition & offline raw evidence gate.

External G11/P05b adapter calls begin_overlay(meta) immediately before each
approved Guide/QAM/Guide+X input, then capture_overlay(before) immediately after
the exact mapped QA screen is observed. No input, IPC command, shell, SSH, file
write/delete, account operation or fallback is performed here. The native
collector only sends Sway IPC GET_TREE (type=4, zero payload) to its exact local
peer and reads the fixed QA file and expected /proc identities; raw evidence is
returned to the caller, which saves it privately in its reviewed /tmp lease.
CLI: python -B sway_overlay_gate.py begin --expected expected.json
     python -B sway_overlay_gate.py capture --before before.json
     python -B sway_overlay_gate.py verify --receipt receipt.json --expected expected.json
Only offline consistency, never a product PASS. Do not print raw evidence in
public summaries; use the returned JSON as a private receipt.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import socket
import stat
import struct
import sys
import time

SCHEMA = 1
MAX_STATE = 128 * 1024
MAX_TREE = 2 * 1024 * 1024
MAX_RECEIPT = 6 * 1024 * 1024
MAX_CASE_RECEIPT = 32 * 1024 * 1024
MAX_STEPS = 12
MAX_CAPTURE_NS = 2_000_000_000
MAX_OPEN_NS = 120_000_000_000
STATE_PATH = "/tmp/aurora-qa-state.json"
MAP = {"guide": ("InGameGuide","left_menu"),
       "qam": ("InGameQam","quick_access"),
       "osk": ("InGameKeyboard","osk")}
RECT = {"x":0,"y":0,"width":1920,"height":1080}
IDENT = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}\Z")
BOOT_ID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\Z")
HEX = re.compile(r"[0-9a-f]{64}\Z")
FAMILY = re.compile(r"^(?:G11|P05b)(?:$|[._-])",re.I)
NATIVE = ("xdg_shell","xwayland")
# Same native ownership boundary as odin_sway/focus.rs:46-114. LayerShell
# overlays do NOT appear as ordinary Sway client nodes: mapped telemetry is
# produced only by LayerQam.ready/unchanged(mapped) in bigpicture/mod.rs:7794+.
HELPERS = {"proton","python","python3","fex","fexloader","wineserver","bwrap",
           "pressure-vessel","conhost","conhost.exe","wineconsole","wineconsole.exe",
           "explorer.exe","winedevice.exe","services.exe","wineboot.exe"}


class GateError(ValueError):
    def __init__(self, code):
        super().__init__(code)
        self.code=code


def require(ok, code):
    if not ok:
        raise GateError(code)


def obj(value, keys, code):
    require(type(value) is dict and set(value)==set(keys),code)
    return value


def pos(n):
    return type(n) is int and n>0


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def unique(pairs):
    out={}
    for k,v in pairs:
        require(k not in out,"sw08.duplicate_json_key")
        out[k]=v
    return out


def json_bytes(raw, limit):
    require(type(raw) is bytes and 0<len(raw)<=limit,"sw08.raw_size")
    try:
        return json.loads(raw.decode("utf-8"),object_pairs_hook=unique,
                          parse_constant=lambda _:require(False,"sw08.nonfinite_json"))
    except (UnicodeError,json.JSONDecodeError,RecursionError):
        raise GateError("sw08.raw_json") from None


def raw_blob(raw, limit):
    json_bytes(raw,limit)
    return {"raw":raw.decode("utf-8"),"sha256":digest(raw)}


def decode_blob(blob, limit):
    obj(blob,("raw","sha256"),"sw08.raw_blob_shape")
    require(type(blob["raw"]) is str,"sw08.raw_blob_string")
    raw=blob["raw"].encode("utf-8")
    require(digest(raw)==blob["sha256"],"sw08.raw_sha")
    return json_bytes(raw,limit)


def case_family(case):
    return type(case) is str and FAMILY.match(case) is not None


def check_identity(identity):
    obj(identity,("boot_id","sway_pid","sway_starttime","session"),"sw08.identity")
    require(type(identity["boot_id"]) is str and BOOT_ID.fullmatch(identity["boot_id"])
         and pos(identity["sway_pid"]) and identity["sway_pid"]>1
         and pos(identity["sway_starttime"]) and type(identity["session"]) is str
         and IDENT.fullmatch(identity["session"]),"sw08.identity")


def check_meta(meta):
    obj(meta,("run","case","event","overlay","identity","target"),"sw08.meta")
    require(all(type(meta[k]) is str and IDENT.fullmatch(meta[k]) for k in ("run","case","event"))
            and case_family(meta["case"]) and type(meta["overlay"]) is str and meta["overlay"] in MAP,"sw08.meta")
    check_identity(meta["identity"])
    t=obj(meta["target"],("app_id","con_id","pid","starttime","aurora_pid","aurora_starttime",
                           "uid","launch_receipt_sha256"),"sw08.target")
    require(all(pos(t[k]) for k in ("app_id","con_id","pid","starttime","aurora_pid","aurora_starttime"))
         and t["app_id"]<=0xffffffff and t["uid"]==1000 and type(t["uid"]) is int
         and min(t["pid"],t["aurora_pid"])>1
         and len({t["pid"],t["aurora_pid"],meta["identity"]["sway_pid"]})==3
         and type(t["launch_receipt_sha256"]) is str and HEX.fullmatch(t["launch_receipt_sha256"])
         and any(c!="0" for c in t["launch_receipt_sha256"]),"sw08.target")


def scope_for(raw, appid, owner):
    require(type(raw) is str and 0<len(raw)<=4096,"sw08.cgroup")
    lines=[line[3:] for line in raw.splitlines() if line.startswith("0::")]
    require(len(lines)==1 and lines[0].startswith("/") and not lines[0].startswith("//"),
            "sw08.cgroup")
    p=lines[0];parts=p[1:].split("/")
    require(all(v not in ("",".","..") and "\\" not in v and not any(ord(c)<32 for c in v) for v in parts),
            "sw08.cgroup")
    indices=[i for i,v in enumerate(parts) if v.startswith("app-aurora-game")]
    unit=f"app-aurora-game{appid}-{owner}.scope"
    require(len(indices)==1 and parts[indices[0]]==unit
         and not any(v.endswith(".scope") for v in parts[:indices[0]]),"sw08.foreign_launch_scope")
    return "/"+"/".join(parts[:indices[0]+1])


def proc_stamp(raw,pid):
    require(type(raw) is str and len(raw)<=8192 and raw.startswith(str(pid)+" ("),
            "sw08.proc_stat")
    _,sep,tail=raw.rpartition(") ")
    fields=tail.split()
    require(sep and len(fields)>=20 and fields[0] not in ("Z","X","x") and fields[19].isdigit()
         and int(fields[19])>0,"sw08.proc_not_live")
    return int(fields[19])


def check_procs(meta, proof):
    obj(proof,("boot_raw","sway","aurora","target"),"sw08.procs")
    t=meta["target"];i=meta["identity"]
    require(type(proof["boot_raw"]) is str and proof["boot_raw"].strip()==i["boot_id"],"sw08.boot_drift")
    for key,pid,start in (("sway",i["sway_pid"],i["sway_starttime"]),("aurora",t["aurora_pid"],t["aurora_starttime"]),
                          ("target",t["pid"],t["starttime"])):
        fields=("pid","uid","stat","cgroup","comm") if key=="target" else ("pid","uid","stat")
        p=obj(proof[key],fields,"sw08.proc_shape")
        require(type(p["pid"]) is int and p["pid"]==pid and type(p["uid"]) is int and p["uid"]==t["uid"]
             and proc_stamp(p["stat"],pid)==start,"sw08.process_generation_drift")
    p=proof["target"]
    comm=p["comm"].strip().casefold() if type(p["comm"]) is str else ""
    require(comm and len(comm)<=255 and comm not in HELPERS and
         not comm.startswith(("proton","python","wineserver","wineconsole","fexloader","pressure-vessel")),
         "sw08.not_game_process")
    return scope_for(p["cgroup"],t["app_id"],t["aurora_pid"])


def check_state(meta,row,*,mapped):
    obj(row,("blob","dev","inode","mtime_ns"),"sw08.state_record")
    require(pos(row["dev"]) and pos(row["inode"]) and pos(row["mtime_ns"]),"sw08.state_stamp")
    state=decode_blob(row["blob"],MAX_STATE);t=meta["target"]
    require(type(state) is dict and type(state.get("screen")) is str and "modal" in state
         and state["modal"]!="launch_dialog","sw08.state_shape_or_spinner")
    game=state.get("running_game")
    require(type(game) is dict and type(game.get("app_id")) is int
         and game["app_id"]==t["app_id"],"sw08.wrong_running_game")
    expected=MAP[meta["overlay"]]
    got=(state["screen"],state["modal"])
    if mapped:
        # Exact public layer state is emitted only on mapped/presented frame.
        require(got==expected,"sw08.overlay_not_mapped")
        if meta["overlay"]=="osk":
            require(state.get("osk_trigger") in ("manual_toggle","steamworks_modal","steamworks_floating"),
                    "sw08.unknown_osk_trigger")
    else:
        require(got!=expected and state["screen"]!=expected[0] and state["modal"]!=expected[1],
                "sw08.overlay_already_mapped_before_action")
    return state


def exact_rect(rect):
    return type(rect) is dict and all(type(rect.get(k)) is int and rect[k]==v for k,v in RECT.items())


def inspect_tree(tree,target):
    require(type(tree) is dict and tree.get("type")=="root","sw08.tree_root")
    stack=[(tree,False)];work=[];seen=set();target_occurrences=0;n=0
    while stack:
        node,in_ws=stack.pop();n+=1
        require(type(node) is dict and n<=20000,"sw08.tree_node")
        ident=node.get("id")
        if ident is not None:
            require(pos(ident) and ident not in seen,"sw08.duplicate_container_id")
            seen.add(ident)
        if ident==target["con_id"]:
            target_occurrences+=1
        if node.get("type")=="workspace" and node.get("name")=="1":
            require(not in_ws,"sw08.nested_workspace")
            work.append(node);in_ws=True
        for key in ("nodes","floating_nodes"):
            children=node.get(key,[])
            require(type(children) is list,"sw08.children_shape")
            stack.extend((v,in_ws) for v in children)
    require(len(work)==1,"sw08.workspace_1_missing_or_ambiguous")
    require(target_occurrences==1,"sw08.target_container_missing")
    ws=work[0]
    # Sway 1.12 serializes the command "layout stacking" as "stacked".
    # The output, not a synthesized workspace.visible flag, identifies the active workspace.
    require(ws.get("layout")=="stacked","sw08.workspace_not_stacking")
    owners=[o for o in tree["nodes"] if o.get("type")=="output"
            and any(child is ws for child in o.get("nodes",[]))]
    require(len(owners)==1 and owners[0].get("name")==ws.get("output")=="DSI-1"
            and owners[0].get("active") is True and owners[0].get("current_workspace")=="1"
            and ws.get("visible") is not False,"sw08.workspace_hidden")
    output=owners[0]
    require(exact_rect(ws.get("rect")),"sw08.workspace_rect")
    stack=[(child,True) for child in ws.get("nodes",[])]+[(child,False) for child in ws.get("floating_nodes",[])]
    selected=[];competing=[]
    while stack:
        node,tiled=stack.pop()
        children=list(node.get("nodes",[]))+list(node.get("floating_nodes",[]))
        stack.extend((child,tiled) for child in node.get("nodes",[]))
        stack.extend((child,False) for child in node.get("floating_nodes",[]))
        require(node.get("type") in ("con","floating_con"),"sw08.bad_workspace_child")
        if children and node.get("layout")!="stacked":
            raise GateError("sw08.nested_split")
        native=node.get("shell") in NATIVE
        target_node=node.get("id")==target["con_id"]
        if target_node:
            require(tiled and node["type"]=="con" and not children and native and type(node.get("pid")) is int
                 and node["pid"]==target["pid"],"sw08.wrong_target_window")
            require(node.get("visible") is True,"sw08.target_not_visible")
            require(exact_rect(node.get("rect")),"sw08.target_rect")
            props=node.get("window_properties") or {}
            require(type(props) is dict and props.get("transient_for") in (None,0)
                 and node.get("transient_for") in (None,0)
                 and node.get("app_id")!="SteamInRust","sw08.target_not_main_game")
            selected.append(node)
        elif node.get("visible") is True and (native or node.get("pid") is not None):
            # Layer-shell Guide/QAM/OSK doesn't appear as a client. Another
            # real visible native window makes target visibility ambiguous.
            rect=node.get("rect")
            if type(rect) is dict and rect.get("width")==1 and rect.get("height")==1:
                continue
            require(native and exact_rect(rect),"sw08.visible_split_or_bad_rect")
            competing.append(node)
    require(len(selected)==1,"sw08.target_not_in_workspace1")
    require(not competing,"sw08.competing_visible_window")
    # No focus=true requirement: Odin layer-shell intentionally steals input;
    # fullscreen_mode may become zero. Geometry and actual visibility are SSoT.
    return {"con_id":target["con_id"],"pid":target["pid"],"rect":dict(selected[0]["rect"]),
            "focused":selected[0].get("focused") is True,"layout":ws["layout"],
            "workspace":ws["name"],"workspace_rect":dict(ws["rect"]),
            "output":output["name"],"active":output["active"],"current_workspace":output["current_workspace"]}


def read_proc(path,limit):
    fd=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    with os.fdopen(fd,"rb") as f:
        raw=f.read(limit+1)
    require(0<len(raw)<=limit,"sw08.proc_read")
    return raw.decode("utf-8")


class NativeReader:
    """Read-only on the exact reviewed local Linux owner, not Windows."""
    def __init__(self):
        require(os.name=="posix" and sys.platform.startswith("linux") and os.geteuid()==1000,
                "sw08.native_odin_owner_only")
    def now(self):
        return time.monotonic_ns(),time.time_ns()
    def state(self):
        fd=os.open(STATE_PATH,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
        with os.fdopen(fd,"rb") as f:
            a=os.fstat(f.fileno())
            require(stat.S_ISREG(a.st_mode) and a.st_uid==1000 and a.st_nlink==1
                 and not a.st_mode&0o022 and 0<a.st_size<=MAX_STATE,"sw08.qa_state_file")
            raw=f.read(MAX_STATE+1)
            b=os.fstat(f.fileno());c=os.lstat(STATE_PATH)
            stamp=lambda s:(s.st_dev,s.st_ino,s.st_size,s.st_mtime_ns,s.st_ctime_ns,s.st_mode,s.st_uid)
            require(len(raw)==a.st_size and stamp(a)==stamp(b)==stamp(c),"sw08.qa_state_changed")
        return {"blob":raw_blob(raw,MAX_STATE),"dev":a.st_dev,"inode":a.st_ino,"mtime_ns":a.st_mtime_ns}
    def procs(self,meta):
        t=meta["target"];i=meta["identity"]
        proof={"boot_raw":read_proc("/proc/sys/kernel/random/boot_id",128)}
        for key,pid in (("sway",i["sway_pid"]),("aurora",t["aurora_pid"]),("target",t["pid"])):
            base=f"/proc/{pid}"
            uid=os.stat(base).st_uid
            entry={"pid":pid,"uid":uid,"stat":read_proc(base+"/stat",8192)}
            if key=="target":
                entry.update(cgroup=read_proc(base+"/cgroup",4096),comm=read_proc(base+"/comm",256))
            require(os.stat(base).st_uid==uid and
                 proc_stamp(read_proc(base+"/stat",8192),pid)==proc_stamp(entry["stat"],pid),
                 "sw08.proc_raced")
            proof[key]=entry
        return proof
    def tree(self,meta):
        i=meta["identity"];uid=meta["target"]["uid"];pid=i["sway_pid"]
        # Do not discover or choose another compositor, use the exact peer.
        path=f"/run/user/{uid}/sway-ipc.{uid}.{pid}.sock"
        st=os.lstat(path)
        require(stat.S_ISSOCK(st.st_mode) and st.st_uid==uid,"sw08.sway_socket_identity")
        deadline=time.monotonic()+1.5
        def exact(sock,n):
            out=bytearray()
            while len(out)<n:
                remaining=deadline-time.monotonic()
                require(remaining>0,"sw08.sway_timeout")
                sock.settimeout(remaining)
                part=sock.recv(n-len(out));require(bool(part),"sw08.sway_eof")
                out.extend(part)
            return bytes(out)
        with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as sock:
            sock.settimeout(1.5);sock.connect(path)
            peer=struct.unpack("3i",sock.getsockopt(socket.SOL_SOCKET,socket.SO_PEERCRED,12))
            require(peer[0]==pid and peer[1]==uid,"sw08.sway_peer_mismatch")
            # i3/Sway IPC GET_TREE, message type 4; *no* command or input.
            sock.sendall(b"i3-ipc"+struct.pack("<II",0,4))
            header=exact(sock,14)
            require(header[:6]==b"i3-ipc","sw08.sway_ipc_magic")
            size,kind=struct.unpack("<II",header[6:])
            require(kind==4 and 0<size<=MAX_TREE,"sw08.sway_ipc_size_or_type")
            raw=exact(sock,size)
        return {"blob":raw_blob(raw,MAX_TREE),"peer":{"pid":peer[0],"uid":peer[1]}}


def begin_overlay(meta,*,reader=None):
    """Observe the still-closed/different layer before the reviewed input."""
    check_meta(meta)
    reader=reader or NativeReader()
    procs=reader.procs(meta);check_procs(meta,procs)
    state=reader.state();check_state(meta,state,mapped=False)
    ns,wall=reader.now()
    require(pos(ns) and pos(wall) and state["mtime_ns"]<=wall,"sw08.before_time")
    return {"schema":SCHEMA,"meta":meta,"nonce":secrets.token_hex(32),
            "sample_ns":ns,"wall_ns":wall,"state":state,"procs":procs}


def verify_before(before):
    obj(before,("schema","meta","nonce","sample_ns","wall_ns","state","procs"),"sw08.before_shape")
    require(type(before["schema"]) is int and before["schema"]==SCHEMA
         and type(before["nonce"]) is str and HEX.fullmatch(before["nonce"])
         and pos(before["sample_ns"]) and pos(before["wall_ns"]),"sw08.before_fields")
    meta=before["meta"];check_meta(meta)
    check_state(meta,before["state"],mapped=False);check_procs(meta,before["procs"])
    require(before["state"]["mtime_ns"]<=before["wall_ns"],"sw08.before_time")
    return meta


def capture_overlay(before,*,reader=None):
    """Synchronous post-map collection; any missing/drifting witness BLOCKS."""
    meta=verify_before(before);reader=reader or NativeReader()
    start,wall_start=reader.now()
    require(0<start-before["sample_ns"]<=MAX_OPEN_NS,"sw08.stale_before")
    p1=reader.procs(meta);s1=reader.state()
    check_state(meta,s1,mapped=True)
    tree=reader.tree(meta)
    s2=reader.state();p2=reader.procs(meta)
    end,wall_end=reader.now()
    packet={"schema":SCHEMA,"before":before,"start_ns":start,"end_ns":end,
            "wall_start_ns":wall_start,"wall_end_ns":wall_end,
            "state_before_tree":s1,"state_after_tree":s2,"tree":tree,
            "procs_before_tree":p1,"procs_after_tree":p2}
    verify_receipt(packet,expected=meta)
    return packet


def verify_receipt(packet,*,expected=None):
    """Semantic raw readback, not trust in 'ok' flags or a screenshot SHA."""
    obj(packet,("schema","before","start_ns","end_ns","wall_start_ns","wall_end_ns",
                "state_before_tree","state_after_tree","tree","procs_before_tree","procs_after_tree"),
        "sw08.receipt_shape")
    require(type(packet["schema"]) is int and packet["schema"]==SCHEMA,"sw08.receipt_schema")
    before=packet["before"];meta=verify_before(before)
    if expected is not None:
        check_meta(expected);require(expected==meta,"sw08.expected_identity_drift")
    start,end=packet["start_ns"],packet["end_ns"]
    ws,we=packet["wall_start_ns"],packet["wall_end_ns"]
    require(all(pos(n) for n in (start,end,ws,we)) and
         0<start-before["sample_ns"]<=MAX_OPEN_NS and 0<end-start<=MAX_CAPTURE_NS
         and before["wall_ns"]<=ws<=we and we-ws<=MAX_CAPTURE_NS,
         "sw08.stale_or_racing_capture")
    a=packet["state_before_tree"];b=packet["state_after_tree"]
    mapped=check_state(meta,a,mapped=True);check_state(meta,b,mapped=True)
    require(a==b and a["blob"]["sha256"]!=before["state"]["blob"]["sha256"]
         and a["mtime_ns"]>before["state"]["mtime_ns"] and before["wall_ns"]<=a["mtime_ns"]<=we,
         "sw08.state_not_fresh_or_drifted")
    scopes=[check_procs(meta,v) for v in
            (before["procs"],packet["procs_before_tree"],packet["procs_after_tree"])]
    require(scopes[0]==scopes[1]==scopes[2]
         and before["procs"]["target"]["cgroup"]==packet["procs_before_tree"]["target"]["cgroup"]==
             packet["procs_after_tree"]["target"]["cgroup"],"sw08.target_scope_drift")
    tree=obj(packet["tree"],("blob","peer"),"sw08.tree_record")
    require(tree["peer"]=={"pid":meta["identity"]["sway_pid"],"uid":meta["target"]["uid"]},
            "sw08.sway_peer_mismatch")
    summary=inspect_tree(decode_blob(tree["blob"],MAX_TREE),meta["target"])
    return {"status":"OVERLAY_GEOMETRY_VERIFIED","case":meta["case"],"event":meta["event"],
            "overlay":meta["overlay"],"target_appid":meta["target"]["app_id"],
            "tree_sha256":tree["blob"]["sha256"],"state_sha256":a["blob"]["sha256"],
            "window":summary,"product_pass":False,
            **({"osk_trigger":mapped["osk_trigger"]} if meta["overlay"]=="osk" else {})}


def check_expectations(cases,expectations):
    wanted={c for c in cases if case_family(c)}
    require(type(expectations) is dict and set(expectations)==wanted,"sw08.plan_expectations")
    for c,steps in expectations.items():
        require(type(steps) is list and len(steps)<=MAX_STEPS,"sw08.plan_steps")
        ids=set()
        for s in steps:
            obj(s,("id","overlay"),"sw08.plan_step")
            require(type(s["id"]) is str and IDENT.fullmatch(s["id"]) and s["id"] not in ids
                 and s["overlay"] in MAP,"sw08.plan_step")
            ids.add(s["id"])
        # These rows specifically exercise a mapped in-game keyboard. Other
        # P05b management-only cases can explicitly declare [] in the plan.
        if c.casefold() in ("g11.01","g11.02"):
            require(any(s["overlay"]=="osk" for s in steps),"sw08.g11_osk_required")


def verify_case(plan,case_id,receipts):
    expected=plan["sw08_expectations"][case_id]
    require(type(receipts) is list and len(receipts)==len(expected),"sw08.missing_or_extra_mapping")
    seen=set();end=None
    for step,packet in zip(expected,receipts):
        verify_receipt(packet)
        meta=packet["before"]["meta"];nonce=packet["before"]["nonce"]
        require(meta["run"]==plan["run"] and meta["case"]==case_id and meta["event"]==step["id"]
             and meta["overlay"]==step["overlay"] and meta["identity"]==plan["identity"],
             "sw08.case_binding")
        require(nonce not in seen and (end is None or packet["before"]["sample_ns"]>end),
             "sw08.replayed_or_reordered_mapping")
        seen.add(nonce);end=packet["end_ns"]


def read_local_json(path,limit):
    p=Path(path);s=p.lstat()
    require(stat.S_ISREG(s.st_mode) and not getattr(s,"st_file_attributes",0)&0x400
         and 0<s.st_size<=limit,"sw08.input_file")
    with p.open("rb") as f:
        opened=os.fstat(f.fileno());raw=f.read(limit+1);after=os.fstat(f.fileno())
    require(os.path.samestat(s,opened) and os.path.samestat(opened,after)
         and len(raw)==s.st_size==after.st_size and s.st_mtime_ns==after.st_mtime_ns,
         "sw08.input_changed")
    return json_bytes(raw,limit)


def main(argv=None):
    p=argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub=p.add_subparsers(dest="cmd",required=True)
    a=sub.add_parser("begin");a.add_argument("--expected",required=True)
    a=sub.add_parser("capture");a.add_argument("--before",required=True)
    a=sub.add_parser("verify");a.add_argument("--receipt",required=True);a.add_argument("--expected",required=True)
    args=p.parse_args(argv)
    try:
        if args.cmd=="begin":
            out=begin_overlay(read_local_json(args.expected,MAX_STATE))
        elif args.cmd=="capture":
            out=capture_overlay(read_local_json(args.before,MAX_STATE*2))
        else:
            out=verify_receipt(read_local_json(args.receipt,MAX_RECEIPT),
                               expected=read_local_json(args.expected,MAX_STATE))
        print(json.dumps(out,ensure_ascii=False,separators=(",",":")))
        return 0
    except (GateError,OSError,TypeError,ValueError,KeyError,OverflowError,RecursionError) as exc:
        print(json.dumps({"status":"BLOCKED","reason":exc.code if isinstance(exc,GateError)
                          else "sw08.read_or_shape_failed","product_pass":False}))
        return 2


if __name__=="__main__":
    raise SystemExit(main())
