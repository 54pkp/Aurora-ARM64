"""Offline verification of the staged, deliberately disabled input increment.

Uses the exact pinned local Sway archive and already signed OWNER layer.
Default suites do not compile. Optional --native-recipients compiles only an
isolated fixture against the exact replayed C; no compositor or device.
"""
from dataclasses import dataclass, replace
from fractions import Fraction as Q
import hashlib
import unittest

from test_odin3_underscan_owner import (
    OWNER, HEADER, OUTPUT, PATCH, OWNER_PREFIX_BYTES, OWNER_PREFIX_SHA,
    OWNER_TOUCHED, INPUT_TOUCHED, TOUCHED, INPUT_PREFIX_BYTES, INPUT_PREFIX_SHA, post_chain, patch_units,
    TOOL_NEW, TOOL_PATHS, TOOL_PREFIX_SHA, TOOL_PREFIX_BYTES,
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
        ordered(region,"viewport_drag_point(seat, node, wlr_icon->drag, &lx, &ly)","return;",
                "wlr_scene_node_set_position(node, lx, ly)")
    routed=only_body(drag,"static bool viewport_drag_point(","static void drag_icon_update_position(")
    ordered(routed,"odin_viewport_seat_point","ODIN_VIEWPORT_REJECT","seat->touch_id != drag->touch_id",
            "viewport_drag_hide","return false;","state->viewport_hid_icon","return true;")
    if "wlr_cursor_warp" in icon:raise ValueError("drag icon must not move physical cursor")


def release_contract(owner,cursor,down,seat):
    touch=only_body(down,"static void handle_touch_down(","static void handle_touch_cancel(")
    ordered(touch,"wlr_seat_client_for_wl_client","odin_viewport_touch_prepare",
            "uint32_t serial=wlr_seat_touch_notify_down",
            "serial ? wlr_seat_touch_get_point","point->surface!=surface",
            "mapped && point->client!=expected","odin_viewport_touch_record",
            "wl_signal_add(&point->events.destroy","wl_list_insert(&e->point_events")
    grouped=only_body(owner,"static bool touch_group_exact(","static bool cancel_owned_touch_group(")
    ordered(grouped,"!client","w->touch_state.grab!=w->touch_state.default_grab",
            "wl_list_for_each(point,&w->touch_state.touch_points,link)",
            "point->client!=client","e->point==point","if (!found) return false",
            "e->point->client!=client","actual==expected")
    cancel=only_body(owner,"static bool cancel_owned_touch_group(","void odin_viewport_retire_inputs(")
    ordered(cancel,"touch_group_exact","detach_point(e)","wlr_seat_touch_notify_cancel")
    ordered(only_body(down,"static void handle_touch_cancel(","static void handle_pointer_axis("),
            "odin_viewport_touch_cancel_group","return;","wlr_seat_touch_notify_cancel")
    ordered(only_body(down,"static void forget_touch_event(","static void handle_touch_motion("),
            "wl_list_remove(&point_event->point_destroy.link)","wl_list_remove(&point_event->link)",
            "free(point_event)","touch_event_destroyed","forget_touch_event")
    ordered(only_body(down,"static void handle_end(","static const struct sway_seatop_impl"),
            "forget_touch_event(point_event)","odin_viewport_retire_inputs(seat)")
    focus=only_body(owner,"static bool pointer_focus_exact(","static size_t pointer_count(")
    ordered(focus,"!contacts.poisoned","p->focused_surface==contacts.pointer_surface",
            "p->focused_client==contacts.pointer_client","p->grab==p->default_grab","!w->drag")
    counts=only_body(owner,"static bool pointer_counts_exact(","static bool touch_group_exact(")
    ordered(counts,"pointer_count(p->buttons[i].button)!=p->buttons[i].n_pressed",
            "pointer_count(e->code)!=wlr_count(p,e->code)")
    button=only_body(owner,"bool odin_viewport_notify_button(","bool odin_viewport_touch_prepare(")
    ordered(button,"device->type!=WLR_INPUT_DEVICE_POINTER","odin_viewport_down_focus_matches",
            "p->grab!=p->default_grab","pointer_focus_exact","pointer_counts_exact",
            "size_t before=wlr_count","wlr_seat_pointer_notify_button","size_t after=wlr_count",
            "after==before+1 && (before || *serial)","after==before-1","e->delivered=pressed")
    retire=only_body(owner,"void odin_viewport_retire_inputs(","bool odin_viewport_filter_edge(")
    ordered(retire,"contacts.retiring=true;contacts.retired=true","detach_focus()",
            "pointer_focus_exact(seat) && pointer_counts_exact(seat)","e->delivered=false",
            "wlr_seat_pointer_notify_button","wlr_seat_pointer_notify_frame",
            "forget_pointer()","cancel_owned_touch_group")
    if "wlr_seat_pointer_send_button" in retire or "end_grab" in retire:
        raise ValueError("release may not bypass current grab")
    ordered(only_body(seat,"void seat_pointer_notify_button(","void seat_consider_warp_to_focus("),
            "viewport_dispatch_seat==seat ? viewport_dispatch_device : NULL",
            "time_msec,button,state==WL_POINTER_BUTTON_STATE_PRESSED","return;",
            "wlr_seat_pointer_notify_button")
    ordered(only_body(seat,"void seatop_button(","void seatop_pointer_motion("),
            "previous_device=viewport_dispatch_device","viewport_dispatch_device=device",
            "seat->seatop_impl->button","viewport_dispatch_device=previous_device")
    for a,b,delivery in (("static void handle_pointer_button(","void dispatch_cursor_axis(","dispatch_cursor_button"),
                         ("static void handle_touch_up(","static void handle_touch_cancel(","seatop_touch_up"),
                         ("static void handle_touch_cancel(","static void handle_touch_motion(","seatop_touch_cancel")):
        ordered(only_body(cursor,a,b),"odin_viewport_filter_edge",delivery,"odin_viewport_finish_edge")
    ordered(only_body(owner,"void odin_viewport_surface_lost(","void odin_viewport_device_gone("),
            "contacts.pointer_surface==surface","contacts.poisoned=true","forget_pointer()")


def gesture_contract(owner,cursor,default,seat):
    ordered(owner,"current.kind==stamp->kind","current.epoch==stamp->epoch")
    scope=only_body(owner,"static bool gesture_scope(","bool odin_viewport_gesture_mapped(")
    ordered(scope,"odin_viewport_input_current","odin_menu_default_op","odin_menu_shields",
            "seat->seatop_data!=g->seatop","config->current_mode!=g->mode",
            "p->focused_surface!=g->surface","p->focused_client!=g->client",
            "seat_is_input_allowed","node_at_coords","surface==g->surface")
    mapped=only_body(owner,"bool odin_viewport_gesture_mapped(","bool odin_viewport_gesture_begin_local(")
    ordered(mapped,"g && g->mapped","odin_viewport_input_stamp(seat,&current)!=ODIN_VIEWPORT_NATIVE")
    retire=only_body(owner,"static void gesture_retire(","static void gesture_clear(")
    ordered(retire,"gesture_detach_focus","g->local","g->seatop==g->seat->seatop_data",
            "odin_viewport_cancel_local_gesture","g->local=false;g->retired=true")
    leave=only_body(owner,"static void gesture_leave_seat(","static bool gesture_scope(")
    ordered(leave,"g->seat!=seat","gesture_retire(g)","g->seat=NULL")
    finish=only_body(owner,"void odin_viewport_gesture_finish_local(","bool odin_viewport_filter_gesture(")
    ordered(finish,"g->seat!=seat","g->local=false;gesture_retire(g);g->closed=true")
    gate=only_body(owner,"bool odin_viewport_filter_gesture(","static bool contact_stamp(")
    ordered(gate,"odin_viewport_input_stamp","gesture_find(device,kind)",
            "g && !g->closed && g->mapped","gesture_retire(g);return true",
            "route!=ODIN_VIEWPORT_MAPPED","gesture_scope(g)",
            "p->events.focus_change","keyboard_state.events.focus_change",
            "if (!g->mapped && route==ODIN_VIEWPORT_NATIVE)",
            "g->prior_mapped","if (g->closed) return true",
            "(int32_t)(time-g->last)<0","seat!=g->seat","!g->local",
            "fingers!=g->fingers","!gesture_scope(g)","g->closed=true")
    if "wlr_pointer_gestures_v1_send_" in gate:
        raise ValueError("mapped client multicast has no begin-recipient proof")
    if "!gestures_neutral()" not in owner:
        raise ValueError("physical native/mapped gesture neutrality missing")
    for kind,steps in (("hold",("begin","end")),("pinch",("begin","update","end")),
                       ("swipe",("begin","update","end"))):
        for step in steps:
            start=f"static void handle_pointer_{kind}_{step}("
            b=cursor[cursor.index(start):].split("\n}",1)[0]
            ordered(b,"odin_menu_input","odin_viewport_filter_gesture(cursor->seat",
                    f"ODIN_VIEWPORT_{kind.upper()}","return;",
                    "cursor_handle_activity_from_device",f"seatop_{kind}_{step}")
            start=f"static void handle_{kind}_{step}("
            b=default[default.index(start):].split("\n}",1)[0]
            if step=="begin":
                ordered(b,"odin_viewport_gesture_mapped","gesture_binding_check",
                        "if (mapped && !odin_viewport_gesture_begin_local","gesture_tracker_begin",
                        "} else if (!mapped) {",f"wlr_pointer_gestures_v1_send_{kind}_begin")
            elif step=="update":
                ordered(b,"odin_viewport_gesture_mapped","gesture_tracker_update",
                        "} else if (!mapped) {",f"wlr_pointer_gestures_v1_send_{kind}_update")
            else:
                ordered(b,"odin_viewport_gesture_mapped","if (mapped) {",
                        "odin_viewport_gesture_finish_local","return;",
                        f"wlr_pointer_gestures_v1_send_{kind}_end",
                        "gesture_tracker_cancel","if (mapped) odin_viewport_gesture_finish_local",
                        "gesture_tracker_end_and_match",
                        "if (mapped) odin_viewport_gesture_finish_local","gesture_binding_execute")
    ordered(seat[seat.index("void seatop_end("):],"odin_viewport_gesture_retire(seat);",
            "seat->seatop_impl->end","free(seat->seatop_data)")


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
        self.assertEqual(touched,INPUT_TOUCHED|TOOL_NEW)
        self.assertEqual(result,self.final)
        self.assertEqual(self.paths,TOUCHED|TOOL_NEW)
        self.assertEqual(self.owner["sway/game_scaling.c"],self.final["sway/game_scaling.c"])
        for k in OWNER_TOUCHED-INPUT_TOUCHED:
            self.assertEqual(self.owner[k],self.final[k])
        with self.assertRaises(ValueError):patch_units(self.final,self.append)
        misplaced=dict(self.owner);misplaced[CURSOR]=b"\n"+misplaced[CURSOR]
        with self.assertRaises(ValueError):patch_units(misplaced,self.append)

    def test_physical_tool_and_original_recipient_wiring(self):
        c,down,drag=self.code[CURSOR],self.code[DOWN],self.code[DRAG]
        tip=only_body(c,"static void handle_tool_tip(","static struct sway_tablet *get_tablet_for_device(")
        ordered(tip,"tool_device_current","odin_viewport_tip_step","ODIN_TIP_END",
                "odin_viewport_tool_end","return;","ODIN_TIP_BEGIN","cursor_viewport_point","node_at_coords",
                "seat_is_input_allowed","wlr_surface_accepts_tablet_v2","odin_viewport_tool_begin")
        motion=only_body(c,"static void handle_tablet_tool_position(","static void handle_tool_axis(")
        ordered(motion,"cursor_viewport_point","ODIN_VIEWPORT_REJECT","odin_viewport_tool_motion","node_at_coords")
        axes=only_body(c,"static void handle_tool_axis(","static void handle_tool_tip(")
        ordered(axes,"odin_viewport_tool_origin","handle_tablet_tool_position","cursor_viewport_point",
                "odin_viewport_tool_axes","wlr_tablet_v2_tablet_tool_notify_pressure")
        start=only_body(down,"bool odin_viewport_tool_begin(","bool odin_viewport_tool_axes(")
        ordered(start,"odin_viewport_default_neutral","wlr_seat_pointer_has_grab","t->grab != &t->default_grab",
                "seatop_begin_down_on_surface","odin_viewport_input_current","tool_destroy.notify","tool_unmap.notify",
                "pointer_focus.notify","odin_viewport_filter_edge","seatop_button","wlr_tablet_v2_tablet_tool_notify_down",
                "wlr_tablet_tool_v2_start_implicit_grab","original_tool_recipient")
        self.assertIn("odin_viewport_tool_device_gone(seat,device)",self.code[OWNER])
        self.assertIn("odin_viewport_tool_button_source(seat,device,button)",self.code[OWNER])
        request=drag[drag.index("static void handle_request_start_drag("):]
        ordered(request,"odin_viewport_input_stamp","wlr_odin_drag_reject_unstarted","return;",
                "wlr_seat_validate_pointer_grab_serial")
        self.assertIn("viewport_drag_hide(node, wlr_icon->drag->data)",drag)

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

    def test_actual_release_lifetime_and_negative_controls(self):
        release_contract(self.code[OWNER],self.code[CURSOR],self.code[DOWN],self.code[DRAG])
        for path,needle in ((OWNER,"point->client!=client"),(OWNER,"p->grab==p->default_grab"),
                            (OWNER,"pointer_count(p->buttons[i].button)!=p->buttons[i].n_pressed"),(OWNER,"after==before+1 && (before || *serial)"),
                            (DOWN,"mapped && point->client!=expected"),(DOWN,"serial ? wlr_seat_touch_get_point"),
                            (DOWN,"odin_viewport_touch_cancel_group"),(DRAG,"viewport_dispatch_device=previous_device")):
            bad=dict(self.code);bad[path]=bad[path].replace(needle,"INVALID",1)
            self.assertNotEqual(bad[path],self.code[path])
            with self.assertRaises(ValueError):release_contract(bad[OWNER],bad[CURSOR],bad[DOWN],bad[DRAG])

    def test_exact_release_prefix(self):
        raw=PATCH.read_bytes()
        signed=raw[:INPUT_PREFIX_BYTES]
        self.assertEqual(hashlib.sha256(signed).hexdigest(),INPUT_PREFIX_SHA)
        signed_input,paths=patch_units(self.base,signed)
        self.assertEqual(paths,TOUCHED)
        release,touched=patch_units(signed_input,raw[INPUT_PREFIX_BYTES:])
        self.assertEqual(touched,INPUT_TOUCHED|TOOL_NEW)
        self.assertEqual(release,self.final)

    def test_exact_gesture_layer_and_source_negative_controls(self):
        raw=PATCH.read_bytes()
        signed=raw[:106562]
        self.assertEqual(hashlib.sha256(signed).hexdigest(),
                         "1171c0b3bcaa343e0c380517f4f22a4eea0b15c4960a9502a50e466789717174")
        prior,paths=patch_units(self.base,signed)
        self.assertEqual(paths,TOUCHED)
        result,touched=patch_units(prior,raw[106562:TOOL_PREFIX_BYTES])
        self.assertEqual(touched,{OWNER,HEADER,CURSOR,DEFAULT,DRAG})
        self.assertEqual(hashlib.sha256(raw[:TOOL_PREFIX_BYTES]).hexdigest(),TOOL_PREFIX_SHA)
        current, tool_paths=patch_units(result,raw[TOOL_PREFIX_BYTES:])
        self.assertEqual(tool_paths,TOOL_PATHS)
        self.assertEqual(current,self.final)
        gesture_contract(self.code[OWNER],self.code[CURSOR],self.code[DEFAULT],self.code[DRAG])
        for path,needle in (
                (OWNER,"current.kind==stamp->kind"),
                (OWNER,"p->focused_client!=g->client"),
                (OWNER,"odin_viewport_input_stamp(seat,&current)!=ODIN_VIEWPORT_NATIVE"),
                (OWNER,"seat!=g->seat"),
                (OWNER,"g->seat=NULL"),
                (OWNER,"g->local=false;gesture_retire(g);g->closed=true"),
                (OWNER,"!gestures_neutral()"),
                (CURSOR,"odin_viewport_filter_gesture(cursor->seat"),
                (DEFAULT,"if (mapped && !odin_viewport_gesture_begin_local"),
                (DEFAULT,"if (mapped) odin_viewport_gesture_finish_local"),
                (DRAG,"odin_viewport_gesture_retire(seat);")):
            bad=dict(self.code)
            bad[path]=bad[path].replace(needle,"INVALID",1)
            self.assertNotEqual(bad[path],self.code[path])
            with self.assertRaises(ValueError):
                gesture_contract(bad[OWNER],bad[CURSOR],bad[DEFAULT],bad[DRAG])

    def test_recipient_scope_registration_and_dispatch(self):
        # Own the actual upstream postimages, not just text in a diff. Preceding
        # signed layers and the default gates must still replay unchanged.
        from test_odin3_underscan_scene import chain, vendor_files, patch_bytes
        raw=PATCH.read_bytes(); prior, _=patch_units(self.base,raw[:135292])
        self.assertEqual(hashlib.sha256(raw[:135292]).hexdigest(),
                         "3b14417204d039ace990f80e2f9d22ed7f35b1b1008fa057962a48ee809cba66")
        result,paths=patch_units(prior,raw[135292:TOOL_PREFIX_BYTES])
        self.assertEqual(paths,{OWNER,HEADER,DEFAULT})
        current, tool_paths=patch_units(result,raw[TOOL_PREFIX_BYTES:])
        self.assertEqual(tool_paths,TOOL_PATHS); self.assertEqual(current,self.final)
        self.assertEqual(hashlib.sha256(patch_bytes("underscan")[:23275]).hexdigest(),
                         "7a79223dfd0a5ad9b0f77df0af65a5d0e2b7afd08a2cda70dc6a1152ca71783e")
        wlr,_=chain(vendor_files()); c=wlr["types/wlr_pointer_gestures_v1.c"].decode()
        owned=only_body(c,"void wlr_odin_gesture_update(", "/* ODIN_STREAM_END */")
        self.assertNotIn("focused_",owned); self.assertNotIn("wl_resource_for_each",owned)
        ordered(owned,"*slot = NULL","wlr_seat_client_next_serial(r->owner)","odin_receiver_detach(r)",
                "zwp_pointer_gesture_hold_v1_send_end")
        for kind in ("hold","pinch","swipe"):
            branch=only_body(c,"static void get_"+kind+"_gesture(", "\n}")
            ordered(branch,"wlr_seat_client_from_pointer_resource","wl_resource_create",
                    "odin_bind_receiver(client, gesture, &"+kind+"_impl, seat_client")
            for phase in (("begin","end") if kind=="hold" else ("begin","update","end")):
                b=only_body(self.code[DEFAULT],f"static void handle_{kind}_{phase}(", "\n}")
                if phase=="begin":
                    ordered(b,"gesture_binding_check","gesture_tracker_begin",
                            "else if (!mapped)","wlr_pointer_gestures_v1_send_"+kind+"_begin",
                            "else {","odin_viewport_gesture_client_begin")
                else:
                    ordered(b,"odin_viewport_gesture_mapped","mapped && odin_viewport_gesture_client_tail",
                            "return;", "gesture_tracker_check", "wlr_pointer_gestures_v1_send_"+kind+"_"+phase)
        ordered(self.code[OWNER],"static void gesture_retire(", "gesture_detach_focus(g)",
                "wlr_odin_gesture_end(&g->recipients,g->last,true)","g->retired=true")
        point_contract(self.code[OWNER])

    def test_gesture_hit_test_uses_complete_wlr_cursor(self):
        # sway/input/cursor.h exposes a pointer, not the wlroots cursor definition.
        # Check the final patched translation unit, not the patch text or another TU.
        owner=self.code[OWNER]
        includes=owner.split('enum phase {',1)[0].splitlines()
        self.assertIn('#include <wlr/types/wlr_cursor.h>',includes)
        scope=only_body(owner,"static bool gesture_scope(","bool odin_viewport_gesture_mapped(")
        self.assertIn("node_at_coords(seat,seat->cursor->cursor->x,seat->cursor->cursor->y,",scope)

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

class ReleaseOracle:
    """Independent exact-ownership policy model only; no C runtime."""
    def __init__(self):
        self.physical=set()
        self.points={}
        self.surfaces={}
        self.buttons={}
        self.focus=("client-a","surface-a")
        self.original=self.focus
        self.default_grab=True
        self.poisoned=False
        self.sent=[]
    def down_touch(self,key,serial,client="client-a"):
        self.physical.add(key)
        if serial:
            self.points[key]=client
            self.surfaces[key]="surface"
    def surface_lost(self,key):
        if key in self.points:self.surfaces[key]=None
    def client_lost(self,client):
        for key in list(self.points):
            if self.points[key]==client:
                del self.points[key]
                del self.surfaces[key]
    def cancel_touch(self,client,actual):
        if not self.default_grab or not actual or actual!=self.points or set(actual.values())!={client}:
            return False
        self.sent.append(("cancel",client))
        self.points.clear()
        self.surfaces.clear()
        return True
    def down_button(self,key,serial,after):
        self.physical.add(key)
        n=sum(k[1]==key[1] for k in self.buttons)
        if after!=n+1 or (not n and not serial):
            self.poisoned=True
            return False
        self.buttons[key]=True
        if not n:self.sent.append(("down",key[1],self.original))
        return True
    def change_focus(self,focus):
        if focus!=self.focus:self.poisoned=True
        self.focus=focus
    def retire_buttons(self,actual):
        counts={b:sum(k[1]==b for k in self.buttons) for _,b in self.buttons}
        if self.poisoned or not self.default_grab or self.focus!=self.original or counts!=actual:
            return False
        self.sent.extend(("up",b,self.original) for b in counts)
        self.buttons.clear()
        return True
    def late_tail(self,key):
        was_held=key in self.physical
        self.physical.discard(key)
        return was_held


class IndependentReleaseOracle(unittest.TestCase):
    def test_touch_serial_group_and_stale_tails(self):
        o=ReleaseOracle();a=("device1",7);b=("device2",8);c=("device2",9)
        o.down_touch(a,21);o.down_touch(b,22);o.down_touch(c,0)
        self.assertNotIn(c,o.points)
        self.assertFalse(o.cancel_touch("client-a",{a:"client-a",b:"client-b"}))
        self.assertFalse(o.cancel_touch("client-a",{a:"client-a"}))
        self.assertTrue(o.cancel_touch("client-a",{a:"client-a",b:"client-a"}))
        self.assertFalse(o.cancel_touch("client-a",{}))
        for k in (b,c,a):self.assertTrue(o.late_tail(k))
        self.assertEqual(o.sent,[("cancel","client-a")])
    def test_touch_surface_loss_then_client_loss_and_tails(self):
        o=ReleaseOracle();a=("panel",1);b=("panel",2)
        o.down_touch(a,21);o.down_touch(b,22)
        # Per pinned wlroots: surface loss leaves point/client alive. Client
        # loss destroys its point, but physical edges remain until terminal.
        o.surface_lost(a)
        self.assertIsNone(o.surfaces[a])
        self.assertEqual(o.surfaces[b],"surface")
        self.assertEqual(o.points,{a:"client-a",b:"client-a"})
        self.assertTrue(o.cancel_touch("client-a",{a:"client-a",b:"client-a"}))
        self.assertTrue(o.late_tail(a));self.assertTrue(o.late_tail(b))
        o=ReleaseOracle();o.down_touch(a,33)
        o.client_lost("client-a")  # no synthetic up
        self.assertNotIn(a,o.surfaces)
        self.assertFalse(o.cancel_touch("client-a",{}))
        self.assertTrue(o.late_tail(a))
        self.assertEqual(o.sent,[])

    def test_pointer_duplicate_count_and_original_focus(self):
        a=("mouse1",272);b=("mouse2",272)
        o=ReleaseOracle()
        self.assertTrue(o.down_button(a,1,1))
        self.assertTrue(o.down_button(b,0,2))
        self.assertFalse(o.retire_buttons({272:1}))
        self.assertTrue(o.retire_buttons({272:2}))
        self.assertTrue(o.late_tail(b));self.assertTrue(o.late_tail(a))
        self.assertEqual(o.sent,[("down",272,o.original),("up",272,o.original)])
        for edge in ("focus_aba","grab"):
            o=ReleaseOracle();self.assertTrue(o.down_button(a,2,1))
            if edge=="focus_aba":
                o.change_focus(("client-b","surface-b"));o.change_focus(o.original)
            else:o.default_grab=False
            self.assertFalse(o.retire_buttons({272:1}))
            self.assertEqual(o.sent,[("down",272,o.original)])
        o=ReleaseOracle();self.assertFalse(o.down_button(a,0,1))
        self.assertFalse(o.retire_buttons({272:1}))
        self.assertEqual(o.sent,[])


class GestureOracle:
    def __init__(self):
        self.entries={}
        self.emitted=[]
    def begin(self,key,scope,t,local):
        old=self.entries.get(key)
        if old and (old.get("ambiguous") or t<old["began"]):return False
        if old and not old["closed"]:
            old["ambiguous"]=True
            old["live"]=False
            return False
        if old and t<=old["last"]:return False
        self.entries[key]={"scope":scope,"began":t,"last":t,"live":local,"closed":False}
        return local
    def device_destroy(self,key):
        self.entries.pop(key,None)
    def revoke(self,scope):
        for e in self.entries.values():
            if e["scope"]==scope:e["live"]=False
    def tail(self,key,scope,t,terminal=False,cancel=False):
        e=self.entries.get(key)
        if not e or e["closed"] or e.get("ambiguous") or t<e["last"]:return False
        if t<=e["began"]:
            e["live"]=False
            return False
        e["last"]=t
        if scope!=e["scope"]:e["live"]=False
        allowed=e["live"]
        if terminal:
            e["closed"]=True
            e["live"]=False
            if allowed and not cancel:self.emitted.append((key,scope))
        return allowed


class IndependentGestureOracle(unittest.TestCase):
    def test_three_gestures_terminal_cancel_and_unbound_client(self):
        for kind in ("hold","pinch","swipe"):
            o=GestureOracle();key=("pad1",kind);scope=("seat1","focus-a",1)
            self.assertTrue(o.begin(key,scope,10,True))
            if kind!="hold":self.assertTrue(o.tail(key,scope,11))
            self.assertTrue(o.tail(key,scope,12,True))
            self.assertFalse(o.tail(key,scope,13,True))
            self.assertTrue(o.begin(key,scope,20,True))
            self.assertFalse(o.tail(key,scope,19,True))
            self.assertTrue(o.tail(key,scope,21,True,True))
            self.assertFalse(o.begin(key,scope,30,False))
            self.assertFalse(o.tail(key,scope,31,True))
            self.assertEqual(o.emitted,[(key,scope)])
    def test_revoke_focus_aba_seat_move_old_tail_and_duplicates(self):
        for kind in ("hold","pinch","swipe"):
            o=GestureOracle();key=("same-device",kind)
            a=("seat1","focus-a",1);b=("seat2","focus-b",2)
            self.assertTrue(o.begin(key,a,10,True))
            o.revoke(a)
            self.assertFalse(o.tail(key,a,11))
            self.assertFalse(o.begin(key,b,12,True))
            self.assertFalse(o.tail(key,b,13,True))
            self.assertFalse(o.begin(key,b,20,True))
            o.device_destroy(key)
            self.assertTrue(o.begin(key,b,20,True))
            self.assertFalse(o.tail(key,a,19,True))
            self.assertTrue(o.tail(key,b,21,True))
            self.assertFalse(o.tail(key,b,22,True))
            self.assertEqual(o.emitted,[(key,b)])
    def test_equal_time_tail_never_executes_and_fresh_neutral_required(self):
        o=GestureOracle();key=("pad","swipe");a=("seat","focus",1)
        self.assertTrue(o.begin(key,a,100,True))
        self.assertFalse(o.tail(key,a,100,True))
        self.assertFalse(o.begin(key,a,101,True))
        self.assertFalse(o.tail(key,a,102,True))
        self.assertFalse(o.begin(key,a,103,True))
        o.device_destroy(key)
        self.assertTrue(o.begin(key,a,103,True))
        self.assertTrue(o.tail(key,a,104,True))
        self.assertEqual(o.emitted,[(key,a)])


def native_recipients(out, compiler):
    """Compile the *replayed* guarded WLR/Sway functions against synthetic sinks."""
    from pathlib import Path
    import os
    import subprocess
    import re
    from test_odin3_underscan_scene import chain, vendor_files
    out=Path(out).resolve()
    out.mkdir(exist_ok=False)  # fresh evidence; never overwrite another run
    wlr,_=chain(vendor_files())
    sway,_=patch_units(post_chain(), PATCH.read_bytes())
    c=wlr["types/wlr_pointer_gestures_v1.c"].decode()
    h=wlr["include/wlr/types/wlr_pointer_gestures_v1.h"].decode()
    owner=sway[OWNER].decode()
    pieces = {
        "odin-receipt-api.inc": only_body(h, "enum wlr_odin_gesture_kind {",
            "struct wlr_pointer_gestures_v1 *wlr_pointer_gestures_v1_create("),
        "odin-receiver.inc": only_body(c,"/* ODIN_RECEIVER_BEGIN:", "/* ODIN_RECEIVER_END */"),
        "odin-stream.inc": only_body(c,"/* ODIN_STREAM_BEGIN:", "/* ODIN_STREAM_END */"),
        "odin-physical.inc": only_body(owner,"#define VIEWPORT_GESTURE_CAP ", "static bool contact_stamp("),
    }
    for name,source in pieces.items():
        (out/name).write_bytes(source.encode())
    fixture=Path(__file__).with_name("test-odin3-gesture-recipients.c").resolve()
    exe=out/("recipient-fixture.exe" if os.name=="nt" else "recipient-fixture")
    cmd=[*compiler,"-std=gnu11","-Wall","-Wextra","-Werror","-O2","-I",str(out),
         str(fixture),"-o",str(exe)]
    subprocess.run(cmd,check=True)
    result=subprocess.run([str(exe)],check=True,capture_output=True,text=True)
    if not re.fullmatch(r"UNDERSCAN_RECIPIENT_C_PASS checks=[1-9][0-9]*\n",result.stdout):
        raise RuntimeError("missing native receipt result: "+repr(result.stdout))
    print(result.stdout.strip())
    print("Synthetic in-memory protocol and input only; real compositor/device NOT_RUN.")


def native_tool_lifetime(out,compiler):
    """Compile and call code extracted verbatim from both fully applied experimental patch chains."""
    import os, re, subprocess
    from pathlib import Path
    from test_odin3_underscan_scene import chain, vendor_files
    out=Path(out).resolve()
    out.mkdir(exist_ok=False)
    sway,_=patch_units(post_chain(),PATCH.read_bytes())
    wlr,_=chain(vendor_files())
    def body(files,path,start,end):
        s=files[path].decode()
        return only_body(s,start,end)
    pieces=(
        body(sway,HEADER,"/* ODIN_TOOL_EDGE_BEGIN:", "/* ODIN_TOOL_EDGE_END */"),
        body(sway,DOWN,"static void tool_finish_protocol(", "static void handle_end("),
        body(sway,DOWN,"static struct seatop_down_event *tool_event(", "void seatop_begin_down("),
        body(wlr,"types/data_device/wlr_drag.c","void wlr_odin_drag_reject_unstarted(", "static void drag_handle_pointer_enter("),
        body(sway,DRAG,"static void viewport_drag_hide(", "static void drag_icon_update_position("),
    )
    (out/"odin-tool-actual.inc").write_bytes(("\n".join(pieces)).encode())
    fixture=Path(__file__).with_name("test-odin3-tool-lifetime.c").resolve()
    exe=out/("tool-lifetime.exe" if os.name=="nt" else "tool-lifetime")
    subprocess.run([*compiler,"-std=gnu11","-Wall","-Wextra","-Werror","-O2","-I",str(out),str(fixture),"-o",str(exe)],check=True)
    result=subprocess.run([str(exe)],check=True,capture_output=True,text=True)
    if not re.fullmatch(r"UNDERSCAN_TOOL_C_PASS checks=[1-9][0-9]*\n",result.stdout):
        raise RuntimeError("missing tool lifetime receipt: "+repr(result.stdout))
    print(result.stdout.strip())
    print("Offline callbacks and stand-in clients; full compositor, ARM and real hardware NOT_RUN.")


if __name__=="__main__":
    import sys
    if len(sys.argv)>=4 and sys.argv[1]=="--native-recipients":
        native_recipients(sys.argv[2],sys.argv[3:])
    elif len(sys.argv)>=4 and sys.argv[1]=="--native-tool-lifetime":
        native_tool_lifetime(sys.argv[2],sys.argv[3:])
    else:
        unittest.main()
