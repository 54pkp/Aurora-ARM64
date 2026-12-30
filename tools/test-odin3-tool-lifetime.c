/* Isolated in-memory callback fixture. The reducer, original-recipient checks,
 * begin/motion/end, loss callbacks and drag handling are extracted verbatim
 * from both fully applied patches; stubs below replace the server and hardware. */
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define BTN_LEFT 272u
#define wl_container_of(p,s,m) ((typeof(s))((char *)(p)-offsetof(typeof(*(s)),m)))
struct wl_listener { void (*notify)(struct wl_listener *,void *); };
struct signal { struct wl_listener *last; };
static void wl_signal_add(struct signal *s,struct wl_listener *l) { s->last=l; }
struct wlr_surface { bool mapped;struct {struct signal unmap;} events; };
struct wlr_input_device { int id; };
struct wlr_tablet_tool { struct {struct signal destroy;} events; };
struct wlr_tablet_tool_v2_grab { int id; };
struct wlr_tablet_tool_client_v2 { int id; };
struct wlr_tablet_v2_tablet_tool { struct wlr_tablet_tool *wlr_tool; struct wlr_surface *focused_surface;
 struct wlr_tablet_tool_client_v2 *current_client;struct wlr_tablet_tool_v2_grab *grab,default_grab;
 bool is_down;uint32_t down_serial,proximity_serial,num_buttons; };
struct sway_tablet_tool { struct wlr_tablet_v2_tablet_tool *tablet_v2_tool;uint32_t odin_tip_time; };
struct wlr_seat_client { int pointers; };
struct wlr_seat_pointer_state { struct wlr_surface *focused_surface;struct wlr_seat_client *focused_client;
 void *grab,*default_grab;uint32_t grab_serial,grab_button,button_count;struct {struct signal focus_change;} events; };
struct wlr_data_source{ int count; };
struct wlr_drag{bool started,cancelling;struct wlr_data_source *source;void *data;int grab_type,touch_id;};
struct wlr_seat { struct wlr_seat_pointer_state pointer_state;struct wlr_drag *drag;int touches,grabs; };
struct sway_cursor {int active_constraint,pressed_button_count,tool_buttons;};
enum odin_viewport_map { ODIN_VIEWPORT_NATIVE,ODIN_VIEWPORT_MAPPED,ODIN_VIEWPORT_REJECT };
struct odin_viewport_input_stamp { enum odin_viewport_map kind;uint32_t generation; };
struct sway_drag{bool viewport_hid_icon,viewport_drag_retired;struct odin_viewport_input_stamp viewport_origin;
 struct sway_seat *seat;struct wlr_drag *wlr_drag;};
struct wlr_scene_node{ bool enabled; };
struct sway_seat { struct wlr_seat *wlr_seat;void *seatop_impl,*seatop_data;
 struct sway_cursor *cursor;uint32_t last_button_serial;int touch_id; };
struct seatop_down_event {struct sway_seat *seat;struct wlr_surface *surface;struct odin_viewport_input_stamp viewport;
 struct sway_tablet_tool *tool;struct wlr_input_device *tool_device;
 struct wlr_tablet_tool_client_v2 *tool_client;struct wlr_seat_client *pointer_client;
 struct wlr_tablet_tool_v2_grab *tool_grab; struct wl_listener tool_destroy,tool_unmap,pointer_focus;
 uint32_t tip_serial,proximity_serial;bool tool_pointer,tool_sending,tool_listening,tool_edge;};
enum {ODIN_VIEWPORT_BUTTON,ODIN_VIEWPORT_DOWN,ODIN_VIEWPORT_UP, WL_POINTER_BUTTON_STATE_PRESSED,
 WL_POINTER_BUTTON_STATE_RELEASED,WLR_DRAG_GRAB_KEYBOARD_TOUCH};
static int seatop_impl,def,checks,tablet_down,tablet_up,pdown,pup,pmotion,tmotion,frames,finish,icon_calls,dispose;
static uint32_t seq; static bool allowed,menu,inside,reject_edge;
static struct odin_viewport_input_stamp stamp;
static struct seatop_down_event rec;
static struct wlr_tablet_tool_v2_grab implicit;
static struct wlr_surface surf,other;
static struct wlr_tablet_tool hardware;
static struct wlr_tablet_v2_tablet_tool t;static struct sway_tablet_tool tool,tool2;
static struct wlr_tablet_tool_client_v2 tc,tc2;static struct wlr_seat_client pc,pc2;
static struct sway_cursor cursor;static struct wlr_seat w;static struct sway_seat seat;
static struct wlr_input_device device={1},dev2={2};
#define CHECK(x) do{++checks;if(!(x)){fprintf(stderr,"check failed line %d: %s\n",__LINE__,#x);exit(1);}}while(0)
static bool seat_is_input_allowed(struct sway_seat *s,struct wlr_surface *h){return s==&seat && h && allowed;}
static bool odin_menu_shields(struct sway_seat *s){(void)s;return menu;}
static bool odin_viewport_input_current(struct sway_seat *s,const struct odin_viewport_input_stamp *v){return s==&seat && stamp.kind!=ODIN_VIEWPORT_REJECT && stamp.kind==v->kind && stamp.generation==v->generation;}
static enum odin_viewport_map odin_viewport_input_stamp(struct sway_seat *s,struct odin_viewport_input_stamp *v){(void)s;*v=stamp;return v->kind;}
static bool odin_viewport_default_neutral(struct sway_seat *s){return s->seatop_impl==&def;}
static bool wlr_tablet_tool_v2_has_implicit_grab(struct wlr_tablet_v2_tablet_tool *p){return p->grab==&implicit;}
static void wlr_tablet_tool_v2_start_implicit_grab(struct wlr_tablet_v2_tablet_tool *p){p->grab=&implicit;}
static void wlr_tablet_v2_tablet_tool_notify_down(struct wlr_tablet_v2_tablet_tool *p){++tablet_down;p->is_down=true;p->down_serial=++seq;}
static void wlr_tablet_v2_tablet_tool_notify_up(struct wlr_tablet_v2_tablet_tool *p){++tablet_up;p->is_down=false;p->grab=&p->default_grab;}
static void wlr_seat_pointer_notify_frame(struct wlr_seat *x){(void)x;frames++;}
static int wlr_seat_touch_num_points(struct wlr_seat *x){return x->touches;}
static bool wlr_seat_pointer_has_grab(struct wlr_seat *x){return (x->grabs&1)!=0;}
static bool wlr_seat_touch_has_grab(struct wlr_seat *x){return (x->grabs&2)!=0;}
static bool wlr_seat_keyboard_has_grab(struct wlr_seat *x){return (x->grabs&4)!=0;}
static bool wl_list_empty(int *p){return !*p;}
static bool odin_viewport_filter_edge(struct sway_seat *s,struct wlr_input_device *d,int k,uint32_t b,int dir,bool discard){
 (void)s;(void)d;(void)k;(void)b;(void)dir;(void)discard;return reject_edge;}
static void odin_viewport_finish_edge(struct sway_seat *s,struct wlr_input_device *d,int k,uint32_t b){(void)s;(void)d;(void)k;(void)b;finish++;}
static void seatop_begin_down_on_surface(struct sway_seat *s,struct wlr_surface *h,double x,double y){
 (void)x;(void)y;rec=(struct seatop_down_event){.seat=s,.surface=h,.viewport=stamp};s->seatop_impl=&seatop_impl;s->seatop_data=&rec;}
static void handle_pointer_motion(struct sway_seat *s,uint32_t time){(void)s;(void)time;pmotion++;}
static void handle_tablet_tool_motion(struct sway_seat *s,struct sway_tablet_tool *p,uint32_t time){(void)s;(void)p;(void)time;tmotion++;}
static void seatop_begin_default(struct sway_seat *);
static void seatop_button(struct sway_seat *,uint32_t,struct wlr_input_device *,uint32_t,int);
static enum odin_viewport_map odin_viewport_seat_point(struct sway_seat *s,bool invert,double *x,double *y){
 (void)s;(void)invert;if(stamp.kind==ODIN_VIEWPORT_NATIVE)return ODIN_VIEWPORT_NATIVE;if(!inside)return ODIN_VIEWPORT_REJECT;
 *x*=2;*y*=2;return stamp.kind;}
static void wlr_scene_node_set_enabled(struct wlr_scene_node *n,bool on){n->enabled=on;++icon_calls;}
static void drag_destroy(struct wlr_drag *d){(void)d;++dispose;}
static void wlr_data_source_destroy(struct wlr_data_source *s){++s->count;}
#include "odin-tool-actual.inc"
static void seatop_begin_default(struct sway_seat *s){
 if(s->seatop_impl==&seatop_impl){tool_finish_protocol(s,&rec);
  if(rec.tool_edge){rec.tool_edge=false;odin_viewport_finish_edge(s,rec.tool_device,ODIN_VIEWPORT_BUTTON,BTN_LEFT);}}
 s->seatop_impl=&def;s->seatop_data=NULL;}
static void seatop_button(struct sway_seat *s,uint32_t tm,struct wlr_input_device *d,uint32_t b,int state){
 (void)tm;CHECK(odin_viewport_tool_button_source(s,d,b));CHECK(!odin_viewport_tool_button_source(s,&dev2,b));
 if(state==WL_POINTER_BUTTON_STATE_PRESSED){pdown++;s->last_button_serial=++seq;w.pointer_state.grab_serial=seq;w.pointer_state.grab_button=b;w.pointer_state.button_count=1;}
 else {pup++;w.pointer_state.button_count=0;}}
static void reset(void){
 allowed=inside=true;menu=reject_edge=false;tablet_down=tablet_up=pdown=pup=pmotion=tmotion=frames=finish=icon_calls=dispose=0;
 stamp=(struct odin_viewport_input_stamp){ODIN_VIEWPORT_MAPPED,7}; surf=(struct wlr_surface){.mapped=true};other=surf;hardware=(struct wlr_tablet_tool){0};
 t=(struct wlr_tablet_v2_tablet_tool){.wlr_tool=&hardware,.focused_surface=&surf,.current_client=&tc,.proximity_serial=44};
 t.grab=&t.default_grab;tool=(struct sway_tablet_tool){&t,10};tool2=tool;pc.pointers=pc2.pointers=1;
 w=(struct wlr_seat){0};w.pointer_state.focused_surface=&surf;w.pointer_state.focused_client=&pc;
 w.pointer_state.grab=w.pointer_state.default_grab=&def;cursor=(struct sway_cursor){0};
 seat=(struct sway_seat){.wlr_seat=&w,.cursor=&cursor,.seatop_impl=&def,.touch_id=7};rec=(struct seatop_down_event){0};}
static bool begin(bool pointer){return odin_viewport_tool_begin(&seat,&tool,&device,&surf,3,5,10,pointer);}
static void end(void){odin_viewport_tool_end(&seat,&tool,&device,30);}
static void test_edges(void){
 for(uint32_t start=0;start<32;start++){uint32_t when[3]={start,UINT32_MAX-start,0x7fffffff+start};
  for(size_t i=0;i<3;i++){uint8_t ph=ODIN_TIP_NEW;uint32_t t0=when[i],ts=0;
   CHECK(odin_viewport_tip_step(&ph,&ts,false,true,t0)==ODIN_TIP_NATIVE && ph==ODIN_TIP_NEW);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,true,t0)==ODIN_TIP_BEGIN && ph==ODIN_TIP_HELD);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,true,t0+1)==ODIN_TIP_EAT);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,false,t0)==ODIN_TIP_EAT);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,false,t0-1)==ODIN_TIP_EAT);
   CHECK(odin_viewport_tip_step(&ph,&ts,false,false,t0+3)==ODIN_TIP_END);
   CHECK(odin_viewport_tip_step(&ph,&ts,false,false,t0+4)==ODIN_TIP_EAT);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,true,t0+10)==ODIN_TIP_BEGIN);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,false,t0+6)==ODIN_TIP_EAT && ph==ODIN_TIP_HELD);
   CHECK(odin_viewport_tip_step(&ph,&ts,true,false,t0+12)==ODIN_TIP_END);
   CHECK(odin_viewport_tip_step(&ph,&ts,false,true,t0+14)==ODIN_TIP_NATIVE);
   CHECK(odin_viewport_tip_step(&ph,&ts,false,false,t0+15)==ODIN_TIP_NATIVE && ph==ODIN_TIP_DRAINED);
  }}
}
static void test_paths(void){
 reset();CHECK(begin(false));CHECK(tablet_down==1 && !pdown && odin_viewport_tool_active(&seat));CHECK(odin_viewport_tool_axes(&seat,&tool));
 CHECK(!odin_viewport_tool_axes(&seat,&tool2));CHECK(!odin_viewport_tool_origin(&seat,&tool,&dev2));CHECK(odin_viewport_tool_origin(&seat,&tool,&device));
 CHECK(odin_viewport_tool_motion(&seat,&tool,&device,19)&&tmotion==1);CHECK(odin_viewport_tool_motion(&seat,&tool,&device,18)&&tmotion==1);
 CHECK(odin_viewport_tool_motion(&seat,&tool2,&device,21)&&tmotion==1);
 odin_viewport_tool_end(&seat,&tool,&dev2,25);CHECK(odin_viewport_tool_active(&seat));
 inside=false;end();CHECK(tablet_up==1 && !odin_viewport_tool_active(&seat));end();CHECK(tablet_up==1 && !pup);
 // Fresh pointer to a non-tablet client, then switch to a fresh v2 hit.
 reset();CHECK(begin(true));CHECK(pdown==1 && !tablet_down && frames==1);CHECK(!odin_viewport_tool_axes(&seat,&tool));
 CHECK(odin_viewport_tool_motion(&seat,&tool,&device,20)&&pmotion==1 && !tmotion);
 end();CHECK(pup==1 && finish==1 && !odin_viewport_tool_active(&seat));CHECK(begin(false));end();CHECK(tablet_down==1 && tablet_up==1 && pdown==1);
 for(int i=0;i<12;i++){reset();CHECK(begin(false));
  switch(i){case 0:t.focused_surface=&other;break;case 1:t.current_client=&tc2;break;case 2:t.proximity_serial++;break;
   case 3:t.down_serial++;break;case 4:t.grab=&t.default_grab;break;case 5:t.is_down=false;break;
   case 6:stamp.generation++;break;case 7:allowed=false;break;case 8:menu=true;break;
   case 9:stamp.kind=ODIN_VIEWPORT_NATIVE;break;case 10:{static struct wlr_drag drag;w.drag=&drag;break;}
   default:rec.tool_unmap.notify(&rec.tool_unmap,NULL);break;}
  CHECK(!odin_viewport_tool_axes(&seat,&tool));odin_viewport_tool_motion(&seat,&tool,&device,22);CHECK(!tmotion);end();
  CHECK(!odin_viewport_tool_active(&seat));if(i<=5||i==7)CHECK(!tablet_up);
 }
 reset();CHECK(begin(false));rec.tool_destroy.notify(&rec.tool_destroy,NULL);end();CHECK(!tablet_up && !odin_viewport_tool_active(&seat));
 reset();CHECK(begin(false));odin_viewport_tool_device_gone(&seat,&dev2);CHECK(odin_viewport_tool_active(&seat));
 odin_viewport_tool_device_gone(&seat,&device);CHECK(!odin_viewport_tool_active(&seat));CHECK(tablet_up==1);
 reset();CHECK(begin(true));w.pointer_state.focused_client=&pc2;rec.pointer_focus.notify(&rec.pointer_focus,NULL);
 w.pointer_state.focused_client=&pc;end();CHECK(!pup && finish==1 && !odin_viewport_tool_active(&seat));
 reset();CHECK(begin(true));w.pointer_state.grab_serial++;end();CHECK(!pup&&finish==1);
 for(int j=0;j<10;j++){reset();switch(j){case 0:menu=true;break;case 1:cursor.active_constraint=1;break;case 2:w.grabs=1;break;
 case 3:w.grabs=2;break;case 4:w.grabs=4;break;case 5:w.touches=1;break;case 6:surf.mapped=false;break;case 7:allowed=false;break;
 case 8:stamp.kind=ODIN_VIEWPORT_NATIVE;break;case 9:stamp.kind=ODIN_VIEWPORT_REJECT;break;}
 CHECK(!begin(false) && !begin(true) && !pdown && !tablet_down);}
 reset();pc.pointers=0;CHECK(!begin(true));pc.pointers=1;t.current_client=NULL;CHECK(!begin(false));
 reset();reject_edge=true;CHECK(!begin(true)&&!pdown);
}
static void test_drags(void){reset();struct wlr_drag d={0};struct wlr_data_source source={0};
 wlr_odin_drag_reject_unstarted(NULL);wlr_odin_drag_reject_unstarted(&d);CHECK(dispose==1);
 d.source=&source;wlr_odin_drag_reject_unstarted(&d);CHECK(dispose==1&&source.count==1);
 d.started=true;wlr_odin_drag_reject_unstarted(&d);d.started=false;d.cancelling=true;wlr_odin_drag_reject_unstarted(&d);CHECK(source.count==1);
 struct sway_drag icon={.viewport_origin=stamp,.seat=&seat,.wlr_drag=&d};d.data=&icon;
 struct wlr_scene_node n={.enabled=true};w.drag=&d;d.grab_type=WLR_DRAG_GRAB_KEYBOARD_TOUCH;d.touch_id=seat.touch_id;
 double x=6,y=7;CHECK(viewport_drag_point(&seat,&n,&d,&x,&y)&&x==12&&y==14&&n.enabled);
 inside=false;CHECK(!viewport_drag_point(&seat,&n,&d,&x,&y)&&!n.enabled);
 inside=true;d.touch_id++;CHECK(!viewport_drag_point(&seat,&n,&d,&x,&y)&&!n.enabled);d.touch_id--;
 CHECK(viewport_drag_point(&seat,&n,&d,&x,&y)&&n.enabled&&icon_calls==2);
 stamp.generation++;CHECK(!viewport_drag_point(&seat,&n,&d,&x,&y)&&!n.enabled&&icon.viewport_drag_retired);
 stamp.kind=ODIN_VIEWPORT_NATIVE;CHECK(!viewport_drag_point(&seat,&n,&d,&x,&y)&&!n.enabled);
 icon.viewport_drag_retired=false;icon.viewport_origin=stamp;icon.viewport_hid_icon=false;n.enabled=false;
 CHECK(viewport_drag_point(&seat,&n,&d,&x,&y)&&!n.enabled);
}
int main(void){test_edges();test_paths();test_drags();printf("UNDERSCAN_TOOL_C_PASS checks=%d\n",checks);return 0;}
