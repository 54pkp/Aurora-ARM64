"""Offline verification of the staged, deliberately disabled input increment.

Uses the exact pinned local Sway archive and already signed OWNER layer.
No C compile, device, compositor, runtime input, or claims of complete routing.
"""
from dataclasses import dataclass, replace
from fractions import Fraction as Q
import hashlib
import unittest

from test_odin3_underscan_owner import (
    OWNER, HEADER, OUTPUT, PATCH, OWNER_PREFIX_BYTES, OWNER_PREFIX_SHA,
    OWNER_TOUCHED, INPUT_TOUCHED, TOUCHED, post_chain, patch_units,
    only_body, ordered, owner_source_contract, centered, forward, inverse,
)

CURSOR="sway/input/cursor.c"
DEFAULT="sway/input/seatop_default.c"
DOWN="sway/input/seatop_down.c"
DRAG="sway/input/seat.c"


def point_contract(code):
    point=only_body(code,"enum odin_viewport_map odin_viewport_seat_point(",
                    "enum odin_viewport_map odin_viewport_seat_delta(")
    ordered(point,"active.phase==EMPTY || active.phase==OBSERVED","return ODIN_VIEWPORT_NATIVE",
            "seat!=active.seat","wlr_output_layout_output_at","!=active.geo.wlr",
            "return ODIN_VIEWPORT_REJECT","odin_viewport_input_map(active.geo.output,inverse")
    if "wlr_box_transform" in point or "wlr_cursor_warp" in point:
        raise ValueError("point map must not rotate or move physical cursor")
    delta=only_body(code,"enum odin_viewport_map odin_viewport_seat_delta(",
                    "enum odin_viewport_map odin_viewport_input_stamp(")
    ordered(delta,"return ODIN_VIEWPORT_NATIVE","seat!=active.seat","active.phase!=INSET",
            "!eligible()","return ODIN_VIEWPORT_REJECT",
            "(double)active.geo.width/active.inner.width",
            "(double)active.geo.height/active.inner.height","*dx=x;*dy=y")
    stamp=only_body(code,"enum odin_viewport_map odin_viewport_input_stamp(",
                    "bool odin_viewport_input_current(")
    ordered(stamp,".kind=ODIN_VIEWPORT_REJECT","active.phase==EMPTY || active.phase==OBSERVED",
            "ODIN_VIEWPORT_NATIVE","seat!=active.seat","active.phase!=INSET","!eligible()",
            ".kind=ODIN_VIEWPORT_MAPPED",".epoch=active.epoch",".generation=active.generation",
            ".request=active.request",".activation=active.geo.activation")
    current=only_body(code,"bool odin_viewport_input_current(","static bool streams_neutral(")
    ordered(current,"==ODIN_VIEWPORT_REJECT","current.kind==stamp->kind",
            "current.epoch==stamp->epoch","current.generation==stamp->generation",
            "current.request==stamp->request","current.activation==stamp->activation")
    neutral=only_body(code,"static bool seat_neutral(","static void observe(")
    for token in ("odin_menu_default_op", "odin_viewport_default_neutral", "odin_menu_shields", "seat->odin_check_drain",
                  "c->pressed_button_count","c->active_constraint","c->simulating_pointer_from_touch",
                  "c->tool_buttons","!wl_list_empty(&c->tablets)","w->pointer_state.button_count",
                  "w->drag","wlr_seat_touch_num_points","wlr_seat_pointer_has_grab",
                  "wlr_seat_touch_has_grab","wlr_seat_keyboard_has_grab","dev->odin_inputs"):
        if token not in neutral: raise ValueError("missing neutral check: "+token)
    apply=only_body(code,"static void apply(","static void release(")
    ordered(apply,"!input_routes_integrated()","INPUT_NOT_INTEGRATED","goto reject;",
            "!eligible()","!seat_neutral(active.seat)","goto reject;",
            "wlr_output_lock_attach_render","wlr_output_lock_software_cursors")
    if "return true;" in only_body(code,"static bool input_routes_integrated(","static pid_t peer("):
        raise ValueError("unproven full input enabled")


def cursor_contract(c):
    hit=only_body(c,"struct sway_node *node_at_coords(","void cursor_rebase(")
    ordered(hit,"odin_viewport_seat_point(seat, true, &lx, &ly)","ODIN_VIEWPORT_REJECT",
            "return NULL","wlr_scene_node_at","wlr_output_layout_output_at")
    if hit.count("odin_viewport_seat_point(")!=1 or "odin_scaling_layout_to_surface(" in hit:
        raise ValueError("double scene/game hit mapping")
    motion=only_body(c,"void pointer_motion(","static void handle_pointer_motion_relative(")
    ordered(motion,"odin_menu_pointer_drain","odin_menu_shields","route == ODIN_VIEWPORT_NATIVE",
            "dx, dy, dx_unaccel, dy_unaccel","route != ODIN_VIEWPORT_MAPPED",
            "odin_viewport_input_stamp","wlr_cursor_move","return;",
            "odin_viewport_seat_delta(cursor->seat, true, &rdx, &rdy)",
            "odin_viewport_seat_delta(cursor->seat, true, &rudx, &rudy)",
            "hit == cursor->seat->wlr_seat->pointer_state.focused_surface",
            "seat_is_input_allowed","odin_scaling_delta(hit, &rdx, &rdy, true)",
            "odin_scaling_delta(hit, &rudx, &rudy, true)")
    ordered(motion,"double sdx = dx, sdy = dy",
            "odin_viewport_seat_delta(cursor->seat, true, &sdx, &sdy)",
            "odin_scaling_delta(surface, &sdx, &sdy, true)","wlr_region_confine",
            "odin_scaling_delta(surface, &dx, &dy, false)",
            "odin_viewport_seat_delta(cursor->seat, false, &dx, &dy)",
            "wlr_cursor_move(cursor->cursor, device, dx, dy)")
    button=only_body(c,"void dispatch_cursor_button(","static void handle_pointer_button(")
    ordered(button,"odin_menu_input","cursor_viewport_point(cursor) == ODIN_VIEWPORT_REJECT",
            "state != WL_POINTER_BUTTON_STATE_RELEASED","!odin_viewport_down_current(cursor->seat)",
            "return;","seatop_button")
    down=only_body(c,"static void handle_touch_down(","static void handle_touch_up(")
    ordered(down,"odin_menu_touch","wlr_cursor_absolute_to_layout_coords","odin_viewport_seat_point",
            "ODIN_VIEWPORT_REJECT","return;","seat->touch_id","seatop_touch_down")
    for a,b in (("static void handle_touch_up(","static void handle_touch_cancel("),
                ("static void handle_touch_cancel(","static void handle_touch_motion(")):
        end=only_body(c,a,b)
        ordered(end,"odin_menu_touch","odin_viewport_input_stamp",
                "route == ODIN_VIEWPORT_MAPPED","cursor->pointer_touch_id == event->touch_id",
                "odin_viewport_down_current(seat)","dispatch_cursor_button")
    touch=only_body(c,"static void handle_touch_motion(","static void handle_touch_frame(")
    ordered(touch,"wlr_cursor_absolute_to_layout_coords","odin_viewport_seat_point",
            "ODIN_VIEWPORT_REJECT","return;","drag_icons_update_position","pointer_motion")
    tablet=only_body(c,"static void handle_tablet_tool_position(","static void handle_tool_axis(")
    ordered(tablet,"wlr_cursor_warp_absolute","cursor_viewport_point",
            "ODIN_VIEWPORT_REJECT","return;","node_at_coords",
            "route == ODIN_VIEWPORT_NATIVE","pointer_motion","else","seatop_pointer_motion")
    for a,b,send in (("static void handle_tool_axis(","static void handle_tool_tip(","wlr_tablet_v2_tablet_tool_notify_pressure"),
                     ("static void handle_tool_tip(","static struct sway_tablet *get_tablet_for_device(","dispatch_cursor_button"),
                     ("static void handle_tool_button(","static void check_constraint_region(","dispatch_cursor_button")):
        ordered(only_body(c,a,b),"cursor_viewport_point(cursor) == ODIN_VIEWPORT_REJECT","return;",send)
    constraint=only_body(c,"static void check_constraint_region(","static void handle_constraint_commit(")
    ordered(constraint,"odin_viewport_seat_point(cursor->seat, true","odin_scaling_layout_to_surface",
            "odin_scaling_surface_to_layout","odin_viewport_seat_point(cursor->seat, false",
            "wlr_cursor_warp_closest")
    hint=only_body(c,"static void warp_to_constraint_cursor_hint(","void handle_constraint_destroy(")
    ordered(hint,"odin_scaling_surface_to_layout","odin_viewport_seat_point(cursor->seat, false",
            "wlr_cursor_warp","wlr_seat_pointer_warp")
    for a,b in (("void cursor_warp_to_container(","void cursor_warp_to_workspace("),
                ("void cursor_warp_to_workspace(","uint32_t get_mouse_bindsym(")):
        ordered(only_body(c,a,b),"odin_viewport_seat_point(cursor->seat, false","ODIN_VIEWPORT_REJECT",
                "return;","wlr_cursor_warp")


def seat_contract(default,down,drag):
    ordered(only_body(default,"static void handle_button(","static void check_focus_follows_mouse("),
            "odin_viewport_seat_point","ODIN_VIEWPORT_REJECT","return;",
            "node_at_coords","trigger_pointer_button_binding")
    for a,b,after in (("static void handle_pointer_motion(","static void handle_tablet_tool_motion(","check_focus_follows_mouse"),
                      ("static void handle_tablet_tool_motion(","static void handle_touch_down(","check_focus_follows_mouse"),
                      ("static void handle_touch_down(","static uint32_t wl_axis_to_button(","seatop_begin_touch_down"),
                      ("static void handle_pointer_axis(","static bool gesture_binding_check(","node_at_coords"),
                      ("static void handle_rebase(","static const struct sway_seatop_impl","node_at_coords")):
        ordered(only_body(default,a,b),"odin_viewport_seat_point","ODIN_VIEWPORT_REJECT","return;",after)
    for a,b,send in (("static void handle_touch_motion(","static void handle_touch_up(","wlr_seat_touch_notify_motion"),
                     ("static void handle_touch_down(","static void handle_touch_cancel(","wlr_seat_touch_notify_down"),
                     ("static void handle_touch_up(","static void handle_touch_down(","wlr_seat_touch_notify_up"),
                     ("static void handle_touch_cancel(","static void handle_pointer_axis(","wlr_seat_touch_notify_cancel"),
                     ("static void handle_button(","static void handle_pointer_motion(","seat_pointer_notify_button"),
                     ("static void handle_pointer_motion(","static void handle_tablet_tool_tip(","wlr_seat_pointer_notify_motion"),
                     ("static void handle_tablet_tool_motion(","static void handle_destroy(","wlr_tablet_v2_tablet_tool_notify_motion"),
                     ("static void handle_tablet_tool_tip(","static void handle_tablet_tool_motion(","wlr_tablet_v2_tablet_tool_notify_up")):
        x=only_body(down,a,b)
        ordered(x,"odin_viewport_input_current(seat, &e->viewport)","return;",send)
        if "motion(" in a and "axis" not in a:
            ordered(x,"odin_viewport_seat_point","odin_scaling_layout_to_surface",send)
    for a,b in (("static void handle_touch_up(","static void handle_touch_down("),
                ("static void handle_touch_cancel(","static void handle_pointer_axis(")):
        ordered(only_body(down,a,b),"point_event->touch_id == event->touch_id","found = true",
                "e->viewport.kind == ODIN_VIEWPORT_MAPPED && !found","return;")
    ordered(only_body(down,"bool odin_viewport_down_current(","void seatop_begin_down("),
            "seat->seatop_impl != &seatop_impl","e->viewport.kind==ODIN_VIEWPORT_MAPPED",
            "odin_viewport_input_current")
    ordered(down,"e->ref_lx = seat->cursor->cursor->x","odin_viewport_input_stamp",
            "odin_viewport_seat_point(seat, true, &e->ref_lx, &e->ref_ly)")
    touch_start=only_body(down,"void seatop_begin_touch_down(","void seatop_begin_down_on_surface(")
    ordered(touch_start,"seatop_begin_down_on_surface","double scene_x = lx, scene_y = ly",
            "odin_viewport_input_stamp(seat, &stamp) == ODIN_VIEWPORT_MAPPED",
            "odin_viewport_seat_point(seat, true, &scene_x, &scene_y) == ODIN_VIEWPORT_MAPPED",
            "e->viewport = stamp","e->ref_lx = scene_x","handle_touch_down(seat, event, lx, ly)")
    ordered(only_body(default,"bool odin_viewport_default_neutral(","void seatop_begin_default("),
            "seat->seatop_impl != &seatop_impl","e->pressed_button_count == 0",
            "e->gestures.type == GESTURE_TYPE_NONE")
    icon=only_body(drag,"static void drag_icon_update_position(","void drag_icons_update_position(")
    for branch,next_branch in (("case WLR_DRAG_GRAB_KEYBOARD_POINTER:","case WLR_DRAG_GRAB_KEYBOARD_TOUCH:"),
                               ("case WLR_DRAG_GRAB_KEYBOARD_TOUCH:","}")):
        region=icon[icon.index(branch):] if branch.endswith("TOUCH:") else only_body(icon,branch,next_branch)
        ordered(region,"odin_viewport_seat_point","ODIN_VIEWPORT_REJECT","return;",
                "wlr_scene_node_set_position(node, lx, ly)")
    if "wlr_cursor_warp" in icon:raise ValueError("drag icon must not move physical cursor")


class ActualInputPatch(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        raw=PATCH.read_bytes()
        cls.prefix=raw[:OWNER_PREFIX_BYTES]
        cls.append=raw[OWNER_PREFIX_BYTES:]
        cls.base=post_chain()
        cls.owner,cls.owner_paths=patch_units(cls.base,cls.prefix)
        cls.final,cls.paths=patch_units(cls.base,raw)
        cls.code={k:cls.final[k].decode() for k in (OWNER,CURSOR,DEFAULT,DOWN,DRAG,OUTPUT)}

    def test_exact_owner_prefix_and_input_scope(self):
        self.assertEqual(hashlib.sha256(self.prefix).hexdigest(),OWNER_PREFIX_SHA)
        self.assertEqual(self.owner_paths,OWNER_TOUCHED)
        result,touched=patch_units(self.owner,self.append)
        self.assertEqual(touched,INPUT_TOUCHED)
        self.assertEqual(result,self.final)
        self.assertEqual(self.paths,TOUCHED)
        self.assertEqual(self.owner["sway/game_scaling.c"],self.final["sway/game_scaling.c"])
        for k in OWNER_TOUCHED-INPUT_TOUCHED:
            self.assertEqual(self.owner[k],self.final[k])
        with self.assertRaises(ValueError):patch_units(self.final,self.append)
        misplaced=dict(self.owner);misplaced[CURSOR]=b"\n"+misplaced[CURSOR]
        with self.assertRaises(ValueError):patch_units(misplaced,self.append)

    def test_actual_guard_and_negative_source_controls(self):
        owner_source_contract(self.code[OWNER],self.code[OUTPUT])
        point_contract(self.code[OWNER])
        for needle in ("current.request==stamp->request","current.activation==stamp->activation",
                       "seat!=active.seat","!seat_neutral(active.seat)","wlr_seat_touch_num_points(w)"):
            bad=self.code[OWNER].replace(needle,"INVALID",1)
            # seat/phase predicate can occur in more than one helper: mutate
            # the precise point witness rather than unrelated earlier checks.
            if needle=="seat!=active.seat":
                start=bad.index("enum odin_viewport_map odin_viewport_seat_point(")
                bad=self.code[OWNER][:start]+self.code[OWNER][start:].replace(needle,"INVALID",1)
            with self.assertRaises(ValueError):point_contract(bad)

    def test_actual_cursor_and_negative_double_map(self):
        cursor_contract(self.code[CURSOR])
        for needle in ("odin_viewport_seat_delta(cursor->seat, true, &sdx, &sdy)",
                       "odin_viewport_seat_delta(cursor->seat, false, &dx, &dy)",
                       "cursor->pointer_touch_id == event->touch_id",
                       "odin_viewport_down_current(cursor->seat)"):
            with self.assertRaises(ValueError):cursor_contract(self.code[CURSOR].replace(needle,"INVALID",1))
        bad=self.code[CURSOR].replace("wlr_scene_node_at(&layer->node, lx, ly, sx, sy)",
            "odin_scaling_layout_to_surface(NULL,lx,ly,&lx,&ly); wlr_scene_node_at(&layer->node, lx, ly, sx, sy)",1)
        with self.assertRaises(ValueError):cursor_contract(bad)

    def test_actual_seatop_and_drag_no_raw_fallback(self):
        seat_contract(self.code[DEFAULT],self.code[DOWN],self.code[DRAG])
        bad=self.code[DOWN].replace("odin_viewport_input_current(seat, &e->viewport)","false",1)
        with self.assertRaises(ValueError):seat_contract(self.code[DEFAULT],bad,self.code[DRAG])
        bad=self.code[DRAG].replace("wlr_scene_node_set_position(node, lx, ly)",
                                    "wlr_scene_node_set_position(node, cursor->x, cursor->y)",1)
        with self.assertRaises(ValueError):seat_contract(self.code[DEFAULT],self.code[DOWN],bad)


@dataclass(frozen=True)
class Stamp:
    kind:str
    seat:int=0
    epoch:int=0
    generation:int=0
    request:int=0
    activation:int=0


def accept_stamp(captured,current):
    return current.kind!="reject" and current==captured


class IndependentInputOracle(unittest.TestCase):
    def test_physical_scene_game_points_and_vectors_roundtrip(self):
        for transform in range(8):
            w,h=(751,1281) if transform%2 else (1281,751)
            box=centered(w,h,Q(4,5))
            l,t,bw,bh=box
            dpi=Q(5,4);ox,oy=Q(-37),Q(19)
            for px,py in [(l-1,t),(l,t-1),(l+bw,t),(l,t+bh)]:
                self.assertIsNone(inverse(box,w,h,px,py))
            for dx,dy in [(Q(7,3),Q(-19,7)),(Q(-1),Q(5)),(Q(0),Q(0))]:
                # Scene derivative (translation and rotation cancel); existing
                # game matrix is applied once per coordinate/vector.
                scene_dx,scene_dy=dx*w/bw,dy*h/bh
                src_w,dst_w=Q(17),Q(23);src_h,dst_h=Q(11),Q(19)
                sx,sy=Q(11),Q(23)
                base=(Q(41)+sx*dst_w/src_w,Q(29)+sy*dst_h/src_h)
                before=forward(box,w,h,*[v*dpi for v in base])
                lx,ly=ox+before[0]/dpi,oy+before[1]/dpi
                after=inverse(box,w,h,(lx+dx-ox)*dpi,(ly+dy-oy)*dpi)
                self.assertIsNotNone(after)
                moved=((after[0]/dpi-Q(41))*src_w/dst_w,
                       (after[1]/dpi-Q(29))*src_h/dst_h)
                self.assertEqual(moved,(sx+scene_dx*src_w/dst_w,sy+scene_dy*src_h/dst_h))
                self.assertEqual((scene_dx*bw/w,scene_dy*bh/h),(dx,dy))

    def test_touch_origin_is_not_physical_cursor_in_bar(self):
        w,h=1281,751;box=centered(w,h,Q(4,5))
        l,t,bw,bh=box
        cursor=(l-1,t+bh//2)
        contact=(l+bw//2,t+bh//2)
        self.assertIsNone(inverse(box,w,h,*cursor))
        self.assertIsNotNone(inverse(box,w,h,*contact))
        # Distinct physical coordinates remain distinct. A valid touch can
        # enter on its own exact mapped point, not on the rejected cursor.
        self.assertNotEqual(cursor,contact)

    def test_native_and_mapped_generation_never_retarget_old_release(self):
        native=Stamp("native");lease=Stamp("mapped",1,7,9,11,3)
        self.assertTrue(accept_stamp(native,native));self.assertTrue(accept_stamp(lease,lease))
        self.assertFalse(accept_stamp(lease,native));self.assertFalse(accept_stamp(native,lease))
        self.assertFalse(accept_stamp(lease,Stamp("reject")))
        for key in ("seat","epoch","generation","request","activation"):
            self.assertFalse(accept_stamp(lease,replace(lease,**{key:getattr(lease,key)+1})))
        # No actual gate is enabled; this hypothetical stamp oracle cannot
        # prove old physical releases are fully drained by Sway.

if __name__=="__main__": unittest.main()
