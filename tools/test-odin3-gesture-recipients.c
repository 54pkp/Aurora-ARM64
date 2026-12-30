/* Isolated test: real, exactly replayed receipt/physical-owner functions are
 * included below. Lists, signals and protocol sinks are synchronous in-memory
 * fixtures. No Wayland client, display, compositor, input device or network. */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static unsigned checks;
#define CHECK(x) do { ++checks; if (!(x)) { fprintf(stderr, "%s:%d: %s\n", \
    __FILE__, __LINE__, #x); exit(1); } } while (0)
struct wl_list { struct wl_list *prev, *next; };
struct wl_listener {
    struct wl_list link; void (*notify)(struct wl_listener *, void *);
    uint64_t registration;
};
struct wl_signal { struct wl_list listener_list; uint64_t last_registration; };
static void wl_list_init(struct wl_list *l) { l->next=l->prev=l; }
static void wl_list_insert(struct wl_list *p, struct wl_list *e) {
    e->next=p->next; e->prev=p; p->next->prev=e; p->next=e;
}
static void wl_list_remove(struct wl_list *e) { e->prev->next=e->next; e->next->prev=e->prev; }
static bool wl_list_empty(const struct wl_list *l) { return l->next==l; }
#define wl_container_of(p,s,m) ((__typeof__(s))((char *)(p) - offsetof(__typeof__(*(s)),m)))
#define wl_list_for_each(s,h,m) for (s=wl_container_of((h)->next,s,m); \
    &s->m!=(h); s=wl_container_of(s->m.next,s,m))
#define wl_resource_for_each(s,h) wl_list_for_each(s,h,link)
static void wl_signal_add(struct wl_signal *s, struct wl_listener *l) {
    /* Re-adding even the same listener is a new registration. */
    if (s->last_registration == UINT64_MAX) abort();
    l->registration = ++s->last_registration;
    wl_list_insert(&s->listener_list, &l->link);
}
static void signal_init(struct wl_signal *s) {
    wl_list_init(&s->listener_list);
    s->last_registration = 0;
}
/* Only a numeric cursor survives a callback. Head insertions keep the live
 * list in descending registration order; rescanning this small fixture skips
 * detached/rebound listeners without retaining a link into freed storage.
 * A recursive emit gets its own cutoff including registrations made by then. */
static struct wl_listener *next_registered(struct wl_signal *s, uint64_t through) {
    for (struct wl_list *p = s->listener_list.next; p != &s->listener_list; p = p->next) {
        struct wl_listener *l = wl_container_of(p, l, link);
        if (l->registration <= through) return l;
    }
    return NULL;
}
static void emit(struct wl_signal *s) {
    uint64_t through = s->last_registration;
    struct wl_listener *l;
    while ((l = next_registered(s, through)) != NULL) {
        through = l->registration - 1;
        l->notify(l, NULL);
    }
}

struct wl_client { unsigned oom; };
struct wl_resource {
    struct wl_client *client; void *user; struct wl_list link;
    void (*destroy)(struct wl_resource *); unsigned begin,update,end,cancel,kind,last;
    int dx,dy,scale,rotation;
};
struct wlr_surface { struct wl_resource *resource; };
struct wlr_seat_client;
struct wlr_seat_pointer_state {
    struct wlr_surface *focused_surface; struct wlr_seat_client *focused_client;
    struct { struct wl_signal focus_change; } events;
};
struct wlr_seat {
    struct wlr_seat_pointer_state pointer_state;
    struct { struct { struct wl_signal focus_change; } events; } keyboard_state;
    bool drag;
};
struct wlr_seat_client {
    struct wl_client *client; struct wlr_seat *seat;
    struct { struct wl_signal destroy; } events; unsigned serial;
};
struct wlr_pointer_gestures_v1 { struct wl_list holds, pinches, swipes; };
static void *wl_resource_get_user_data(struct wl_resource *r) { return r->user; }
static struct wl_list *wl_resource_get_link(struct wl_resource *r) { return &r->link; }
static struct wl_client *wl_resource_get_client(struct wl_resource *r) { return r->client; }
static void wl_resource_destroy(struct wl_resource *r) {
    if (r->destroy) r->destroy(r);
    r->destroy=NULL; r->user=NULL;
}
static void wl_resource_set_implementation(struct wl_resource *r, const void *impl,
        void *data, void (*destroy)(struct wl_resource *)) {
    (void)impl; r->user=data; r->destroy=destroy;
}
static void wl_client_post_no_memory(struct wl_client *c) { ++c->oom; }
static unsigned wlr_seat_client_next_serial(struct wlr_seat_client *c) { return ++c->serial; }
static int wl_fixed_from_double(double x) { return (int)(256*x); }
#include "odin-receipt-api.inc"
#define SINK(k,tag) \
static void zwp_pointer_gesture_##k##_v1_send_begin(struct wl_resource *r, unsigned serial, \
        unsigned time, struct wl_resource *surface, unsigned fingers) { \
    CHECK(r->kind==tag && serial && surface->client==r->client && fingers==3); ++r->begin; r->last=time; \
} \
static void zwp_pointer_gesture_##k##_v1_send_end(struct wl_resource *r, unsigned serial, \
        unsigned time, bool cancelled) { \
    CHECK(r->kind==tag && serial && r->begin==r->end+1); ++r->end; r->cancel+=cancelled; r->last=time; \
}
SINK(hold,WLR_ODIN_GESTURE_HOLD)
SINK(pinch,WLR_ODIN_GESTURE_PINCH)
SINK(swipe,WLR_ODIN_GESTURE_SWIPE)
static void zwp_pointer_gesture_swipe_v1_send_update(struct wl_resource *r,unsigned t,int x,int y) {
    CHECK(r->kind==WLR_ODIN_GESTURE_SWIPE && r->begin==r->end+1);
    ++r->update; r->last=t; r->dx=x; r->dy=y;
}
static void zwp_pointer_gesture_pinch_v1_send_update(struct wl_resource *r,unsigned t,int x,int y,int s,int rot) {
    CHECK(r->kind==WLR_ODIN_GESTURE_PINCH && r->begin==r->end+1);
    ++r->update; r->last=t; r->dx=x; r->dy=y; r->scale=s; r->rotation=rot;
}
#include "odin-receiver.inc"
#include "odin-stream.inc"

enum odin_viewport_map { ODIN_VIEWPORT_NATIVE, ODIN_VIEWPORT_REJECT, ODIN_VIEWPORT_MAPPED };
enum odin_viewport_edge_phase { ODIN_VIEWPORT_DOWN,ODIN_VIEWPORT_UPDATE,ODIN_VIEWPORT_UP };
enum odin_viewport_gesture_kind { ODIN_VIEWPORT_HOLD, ODIN_VIEWPORT_PINCH, ODIN_VIEWPORT_SWIPE };
struct wlr_input_device { struct { struct wl_signal destroy; } events; };
struct odin_viewport_input_stamp { enum odin_viewport_map kind; unsigned generation; };
struct fake_cursor { double x,y; };
struct sway_cursor { struct fake_cursor *cursor; bool active_constraint; unsigned pressed_button_count; };
struct sway_seat {
    struct wlr_seat *wlr_seat; struct sway_cursor *cursor; void *seatop_data;
    struct wlr_surface *hit; unsigned generation; enum odin_viewport_map route;
    bool admitted, shields, grabbed, neutral, default_op;
};
static struct { void *current_mode; } cfg, *config=&cfg;
static struct { struct wlr_pointer_gestures_v1 *pointer_gestures; } input;
static struct { __typeof__(input) *input; } server={&input};
static enum odin_viewport_map odin_viewport_input_stamp(struct sway_seat *s,struct odin_viewport_input_stamp *p) {
    *p=(struct odin_viewport_input_stamp){s->route,s->generation}; return s->route;
}
static bool odin_viewport_input_current(struct sway_seat *s,struct odin_viewport_input_stamp *p) {
    return s->generation==p->generation && s->route==p->kind;
}
static bool odin_menu_default_op(struct sway_seat *s) { return s->default_op; }
static bool odin_menu_shields(struct sway_seat *s) { return s->shields; }
static bool odin_viewport_default_neutral(struct sway_seat *s) { return s->neutral; }
static bool seat_is_input_allowed(struct sway_seat *s,struct wlr_surface *surface) { return s->admitted && surface; }
static void node_at_coords(struct sway_seat *s,double x,double y,struct wlr_surface **out,double *sx,double *sy) {
    (void)x; (void)y; *out=s->hit; *sx=1; *sy=2;
}
static void odin_viewport_cancel_local_gesture(struct sway_seat *s) { (void)s; }
#define wlr_seat_pointer_has_grab(s) ((void)(s),false)
#define wlr_seat_touch_has_grab(s) ((void)(s),false)
#define wlr_seat_keyboard_has_grab(s) ((void)(s),false)
#include "odin-physical.inc"

struct fixture {
    struct wlr_pointer_gestures_v1 registry;
    struct wl_client clients[2];
    struct wl_resource sr[2], receivers[5]; struct wlr_surface surfaces[2];
    struct wlr_seat_client owners[2]; struct wlr_seat w;
    struct fake_cursor pos; struct sway_cursor cursor; struct sway_seat seat;
    struct wlr_input_device device; enum odin_viewport_gesture_kind k;
};
static void focus(struct fixture *f,int i) {
    f->w.pointer_state.focused_client=&f->owners[i];
    f->w.pointer_state.focused_surface=f->seat.hit=&f->surfaces[i];
    emit(&f->w.pointer_state.events.focus_change);
}
static void setup(struct fixture *f,enum odin_viewport_gesture_kind k) {
    memset(f,0,sizeof(*f)); f->k=k;
    wl_list_init(&f->registry.holds);wl_list_init(&f->registry.pinches);wl_list_init(&f->registry.swipes);
    for (int i=0;i<2;i++) {
        f->sr[i].client=&f->clients[i]; f->surfaces[i].resource=&f->sr[i];
        f->owners[i].client=&f->clients[i]; f->owners[i].seat=&f->w; signal_init(&f->owners[i].events.destroy);
    }
    signal_init(&f->device.events.destroy); signal_init(&f->w.pointer_state.events.focus_change);
    signal_init(&f->w.keyboard_state.events.focus_change);
    f->seat.wlr_seat=&f->w; f->seat.cursor=&f->cursor; f->cursor.cursor=&f->pos;
    f->seat.generation=1; f->seat.route=ODIN_VIEWPORT_MAPPED;
    f->seat.admitted=f->seat.neutral=f->seat.default_op=true;
    cfg.current_mode=&f->registry; f->seat.seatop_data=&f->w; input.pointer_gestures=&f->registry;
    focus(f,0);
}
static void bind_to(struct fixture *f,int no,int owner) {
    struct wl_resource *r=&f->receivers[no]; CHECK(!r->destroy);
    *r=(struct wl_resource){.client=&f->clients[owner],.kind=(unsigned)f->k};
    struct wl_list *l=f->k==ODIN_VIEWPORT_HOLD ? &f->registry.holds :
        f->k==ODIN_VIEWPORT_PINCH ? &f->registry.pinches : &f->registry.swipes;
    odin_bind_receiver(r->client,r,NULL,&f->owners[owner],l); CHECK(r->user && r->destroy);
}
static bool gate(struct fixture *f,enum odin_viewport_edge_phase p,unsigned time) {
    return odin_viewport_filter_gesture(&f->seat,&f->device,f->k,p,time,p==ODIN_VIEWPORT_UP?0:3,true,false);
}
static void begin(struct fixture *f,unsigned time) {
    if (!gate(f,ODIN_VIEWPORT_DOWN,time)) {
        CHECK(odin_viewport_gesture_mapped(&f->seat,&f->device,f->k));
        odin_viewport_gesture_client_begin(&f->seat,&f->device,f->k,time);
    }
}
static void tail(struct fixture *f,enum odin_viewport_edge_phase p,unsigned time,bool cancel) {
    if (!gate(f,p,time)) {
        CHECK(odin_viewport_gesture_client_tail(&f->seat,&f->device,f->k,time,
            p==ODIN_VIEWPORT_UP,cancel,1.25,-2.5,1.5,-15.0));
    }
}
static void finish(struct fixture *f) {
    emit(&f->device.events.destroy);
    CHECK(gestures_neutral());
    for (unsigned i=0;i<5;i++) wl_resource_destroy(&f->receivers[i]);
    CHECK(wl_list_empty(&f->registry.holds) && wl_list_empty(&f->registry.pinches) && wl_list_empty(&f->registry.swipes));
    for(int i=0;i<2;i++) CHECK(wl_list_empty(&f->owners[i].events.destroy.listener_list));
}
static void memberships(enum odin_viewport_gesture_kind k) {
    struct fixture f; setup(&f,k); struct wl_resource *r=f.receivers;
    bind_to(&f,0,0); bind_to(&f,1,0); bind_to(&f,2,1);
    begin(&f,100); CHECK(r[0].begin==1 && r[1].begin==1 && !r[2].begin);
    /* Later bind and reused resource storage do not inherit membership. */
    bind_to(&f,3,0); wl_resource_destroy(&r[1]); bind_to(&f,1,0);
    if (k!=ODIN_VIEWPORT_HOLD) {
        tail(&f,ODIN_VIEWPORT_UPDATE,110,false);
        CHECK(r[0].update==1 && r[0].dx==320 && r[0].dy==-640);
        if (k==ODIN_VIEWPORT_PINCH) CHECK(r[0].scale==384 && r[0].rotation==-3840);
    }
    focus(&f,1); CHECK(r[0].end==1 && r[0].cancel==1);
    tail(&f,ODIN_VIEWPORT_UP,115,false); tail(&f,ODIN_VIEWPORT_UP,116,true);
    for(int i=1;i<=3;i++) CHECK(!r[i].begin && !r[i].update && !r[i].end);
    begin(&f,120); CHECK(r[2].begin==1 && !r[2].end);
    tail(&f,ODIN_VIEWPORT_UP,115,true); CHECK(!r[2].end);
    tail(&f,ODIN_VIEWPORT_UP,130,false); tail(&f,ODIN_VIEWPORT_UP,131,true);
    CHECK(r[2].end==1 && !r[2].cancel && r[2].last==130 && r[0].end==1);
    finish(&f);
}
static void revoke(enum odin_viewport_gesture_kind k,int how) {
    struct fixture f; setup(&f,k); bind_to(&f,0,0); bind_to(&f,1,1);
    struct wl_resource *r=f.receivers; begin(&f,10); bind_to(&f,2,0);
    switch (how) {
    case 0: emit(&f.w.keyboard_state.events.focus_change); break;
    case 1: gesture_leave_seat(&f.seat,&f.device); break;
    case 2: gesture_leave_seat(&f.seat,NULL); break;
    case 3: emit(&f.device.events.destroy); break;
    case 4: odin_viewport_gesture_retire(&f.seat); break;
    case 5: ++f.seat.generation; break;
    case 6: emit(&f.owners[0].events.destroy); break;
    case 7: wl_resource_destroy(&r[0]); bind_to(&f,0,0); break;
    case 8: begin(&f,11); break; /* ambiguity never reassigns a terminal */
    case 9: f.seat.admitted=false; break;
    case 10: f.seat.hit=&f.surfaces[1]; break;
    case 11: f.seat.shields=true; break;
    case 12: f.seat.seatop_data=NULL; break;
    case 13: f.seat.route=ODIN_VIEWPORT_NATIVE; break;
    }
    tail(&f,ODIN_VIEWPORT_UP,20,true); tail(&f,ODIN_VIEWPORT_UP,21,true);
    CHECK(r[0].end==(unsigned)(how!=6 && how!=7)); CHECK(r[0].cancel==r[0].end);
    CHECK(!r[1].end && !r[2].end && !r[2].begin);
    if (how==8) { focus(&f,1); begin(&f,30); tail(&f,ODIN_VIEWPORT_UP,40,false); CHECK(!r[1].begin && !r[1].end); }
    finish(&f);
}
static void reentry(enum odin_viewport_gesture_kind k) {
    struct fixture f; setup(&f,k); bind_to(&f,0,0); bind_to(&f,1,1);
    begin(&f,100); CHECK(!gate(&f,ODIN_VIEWPORT_UP,120));
    focus(&f,1); /* changed between cursor filter and seatop dispatch */
    CHECK(odin_viewport_gesture_client_tail(&f.seat,&f.device,k,120,true,false,0,0,1,0));
    CHECK(f.receivers[0].end==1 && f.receivers[0].cancel==1 && !f.receivers[1].end);
    begin(&f,130); tail(&f,ODIN_VIEWPORT_UP,140,false);
    CHECK(f.receivers[1].begin==1 && f.receivers[1].end==1 && !f.receivers[1].cancel);
    finish(&f);
}
static void empty_and_wrap(enum odin_viewport_gesture_kind k) {
    struct fixture f; setup(&f,k); begin(&f,50); bind_to(&f,0,0);
    tail(&f,ODIN_VIEWPORT_UP,55,false); CHECK(!f.receivers[0].begin && !f.receivers[0].end);
    finish(&f);
    setup(&f,k); bind_to(&f,0,0); begin(&f,UINT32_MAX-3);
    tail(&f,ODIN_VIEWPORT_UP,2,false);
    CHECK(f.receivers[0].begin==1 && f.receivers[0].end==1 && f.receivers[0].last==2);
    finish(&f);
}
static void seat_client_instances(enum odin_viewport_gesture_kind k) {
    struct fixture f; setup(&f,k); struct wl_resource *r=f.receivers;
    bind_to(&f,0,0);
    /* Same transport client, different live seat-client instance. */
    struct wlr_seat other_seat={0};
    struct wlr_seat_client other={.client=&f.clients[0],.seat=&other_seat};
    signal_init(&other.events.destroy);
    struct wl_list *registry=k==ODIN_VIEWPORT_HOLD ? &f.registry.holds :
        k==ODIN_VIEWPORT_PINCH ? &f.registry.pinches : &f.registry.swipes;
    r[1]=(struct wl_resource){.client=other.client,.kind=(unsigned)k};
    odin_bind_receiver(r[1].client,&r[1],NULL,&other,registry);
    begin(&f,10); CHECK(r[0].begin==1 && !r[1].begin);
    emit(&f.owners[0].events.destroy);
    /* Every resource bound to the extinguished owner is inert. A new owner
     * at the same address (and client identity) only owns its new resource. */
    f.owners[0]=(struct wlr_seat_client){.client=&f.clients[0],.seat=&f.w};
    signal_init(&f.owners[0].events.destroy); bind_to(&f,2,0);
    tail(&f,ODIN_VIEWPORT_UP,20,true); CHECK(!r[0].end && !r[1].end && !r[2].end);
    begin(&f,25); tail(&f,ODIN_VIEWPORT_UP,30,false);
    CHECK(r[0].begin==1 && !r[0].end && !r[1].begin && !r[1].end);
    CHECK(r[2].begin==1 && r[2].end==1 && !r[2].cancel);
    finish(&f); CHECK(wl_list_empty(&other.events.destroy.listener_list));
}
/* Exercise real fixture registration, not a copy of the dispatch algorithm. */
struct signal_case {
    struct wl_signal signal;
    struct wl_listener head, rebound, tail;
    char trace[12];
    size_t n;
    bool nested;
};
static void marked(struct signal_case *p, char tag) {
    CHECK(p->n + 1 < sizeof(p->trace));
    p->trace[p->n++] = tag;
    p->trace[p->n] = 0;
}
static void signal_tail(struct wl_listener *l, void *data) {
    (void)data;
    struct signal_case *p = wl_container_of(l, p, tail);
    marked(p, 'T');
}
static void signal_retired(struct wl_listener *l, void *data) {
    (void)data;
    struct signal_case *p = wl_container_of(l, p, rebound);
    marked(p, 'X'); /* A listener removed before delivery must not run. */
}
static void signal_rebound(struct wl_listener *l, void *data) {
    (void)data;
    struct signal_case *p = wl_container_of(l, p, rebound);
    marked(p, 'R');
}
static void signal_head(struct wl_listener *l, void *data) {
    (void)data;
    struct signal_case *p = wl_container_of(l, p, head);
    marked(p, 'H');
    wl_list_remove(&l->link);
    wl_list_remove(&p->rebound.link);
    p->rebound.notify = signal_rebound;
    wl_signal_add(&p->signal, &p->rebound);
    if (p->nested) emit(&p->signal);
}
static void signal_mutation(bool nested) {
    struct signal_case p = { .nested = nested };
    signal_init(&p.signal);
    p.tail.notify = signal_tail;
    p.rebound.notify = signal_retired;
    p.head.notify = signal_head;
    wl_signal_add(&p.signal, &p.tail);
    wl_signal_add(&p.signal, &p.rebound);
    wl_signal_add(&p.signal, &p.head);
    emit(&p.signal);
    CHECK(strcmp(p.trace, nested ? "HRTT" : "HT") == 0);
    emit(&p.signal);
    CHECK(strcmp(p.trace, nested ? "HRTTRT" : "HTRT") == 0);
    wl_list_remove(&p.rebound.link);
    wl_list_remove(&p.tail.link);
    CHECK(wl_list_empty(&p.signal.listener_list));
    emit(&p.signal);
    CHECK(strcmp(p.trace, nested ? "HRTTRT" : "HTRT") == 0);
}
int main(void) {
    signal_mutation(false);
    signal_mutation(true);
    for (int k=ODIN_VIEWPORT_HOLD;k<=ODIN_VIEWPORT_SWIPE;k++) {
        memberships(k); reentry(k); empty_and_wrap(k); seat_client_instances(k);
        for(int how=0;how<=13;how++) revoke(k,how);
    }
    printf("UNDERSCAN_RECIPIENT_C_PASS checks=%u\n",checks);
    return 0;
}
