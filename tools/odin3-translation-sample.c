/* A disposable graphics client for the Odin ARM64 translation tests.
 * No account, Steam API, game files, storage, input, network or manual exit.
 * Build as x86-64 Linux (SDL2/OpenGL) or Windows (D3D11).
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WIDTH 1920
#define HEIGHT 1080
#define FRAMES 180

#ifdef _WIN32
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>

static void receipt(const char *line) {
    puts(line);
    fflush(stdout);
}

static int failed(const char *stage, HRESULT status) {
    printf("error %s %08lx\n", stage, (unsigned long)status);
    return 1;
}

int main(void) {
    HINSTANCE app=GetModuleHandleA(NULL);
    WNDCLASSA cls = {0};
    cls.hInstance = app;
    cls.lpszClassName = "OdinPresentationSample";
    cls.lpfnWndProc = DefWindowProcA;
    SetProcessDPIAware();
    if (!RegisterClassA(&cls))
        return failed("register",GetLastError());
    HWND window=CreateWindowA(cls.lpszClassName,"Odin D3D11",WS_POPUP|WS_VISIBLE,
        0,0,WIDTH,HEIGHT,NULL,NULL,app,NULL);
    if (!window)
        return failed("window",GetLastError());
    ShowWindow(window,SW_SHOW);
    DXGI_SWAP_CHAIN_DESC desc={0};
    desc.BufferDesc.Width=WIDTH;
    desc.BufferDesc.Height=HEIGHT;
    desc.BufferDesc.Format=DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count=1;
    desc.BufferUsage=DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount=2;
    desc.OutputWindow=window;
    desc.Windowed=TRUE;
    desc.SwapEffect=DXGI_SWAP_EFFECT_DISCARD;
    IDXGISwapChain *swap=NULL;
    ID3D11Device *device=NULL;
    ID3D11DeviceContext *context=NULL;
    D3D_FEATURE_LEVEL level=0;
    HRESULT hr=D3D11CreateDeviceAndSwapChain(NULL,D3D_DRIVER_TYPE_HARDWARE,NULL,0,
        NULL,0,D3D11_SDK_VERSION,&desc,&swap,&device,&level,&context);
    if (FAILED(hr)) return failed("device",hr);
    const IID texture_iid = {0x6f15aaf2,0xd208,0x4e89,{0x9a,0xb4,0x48,0x95,0x35,0xd3,0x4f,0x9c}};
    ID3D11Texture2D *texture=NULL;
    hr=IDXGISwapChain_GetBuffer(swap,0,&texture_iid,(void**)&texture);
    if (FAILED(hr)) return failed("buffer",hr);
    ID3D11RenderTargetView *view=NULL;
    hr=ID3D11Device_CreateRenderTargetView(device,(ID3D11Resource*)texture,NULL,&view);
    if (FAILED(hr)) return failed("view",hr);
    MSG msg;
    int visible=0;
    for (int i=0;i<FRAMES;i++) {
        while (PeekMessageA(&msg,NULL,0,0,PM_REMOVE)) {
            if(msg.message==WM_QUIT) return failed("quit",S_FALSE);
            TranslateMessage(&msg);
            DispatchMessageA(&msg);
        }
        float color[4]={0.12f,0.32f,0.27f+0.20f*i/FRAMES,1};
        ID3D11DeviceContext_ClearRenderTargetView(context,view,color);
        hr=IDXGISwapChain_Present(swap,1,0);
        if (FAILED(hr)) return failed("present",hr);
        if(hr==S_OK) ++visible;
        Sleep(6);
    }
    char completion[112];
    snprintf(completion,sizeof(completion),"d3d11 presented=%d feature=%x wayland=%d x11=%d",
        visible,(unsigned)level,GetModuleHandleA("winewayland.drv")!=NULL,
        GetModuleHandleA("winex11.drv")!=NULL);
    if (visible == FRAMES) receipt("odin-stage: presented-180");
    receipt(completion);
    /* Some launchers swallow stdout. Allow the isolated compositor to
     * identify the actual test window and confirm the final swap count. */
    SetWindowTextA(window,completion);
    for(int i=0;i<32;i++) {
        while(PeekMessageA(&msg,NULL,0,0,PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageA(&msg);
        }
        Sleep(16);
    }
    ID3D11RenderTargetView_Release(view);
    ID3D11Texture2D_Release(texture);
    ID3D11DeviceContext_Release(context);
    IDXGISwapChain_Release(swap);
    ID3D11Device_Release(device);
    receipt("odin-stage: released");
    if (!DestroyWindow(window)) return failed("destroy",GetLastError());
    receipt("odin-stage: destroyed");
    return visible==0;
}
#else
#include <dlfcn.h>
#include <unistd.h>
#define SYM(lib, type, name, args) \
    type (*name)args=(type (*)args)dlsym(lib,#name); \
    if(!name){puts("missing " #name);return 1;}
int main(void) {
    void *sdl=dlopen("libSDL2-2.0.so.0",RTLD_NOW|RTLD_LOCAL);
    if(!sdl){puts("missing SDL2");return 1;}
    SYM(sdl,int,SDL_Init,(unsigned));
    SYM(sdl,const char*,SDL_GetCurrentVideoDriver,(void));
    SYM(sdl,void*,SDL_CreateWindow,(const char*,int,int,int,int,unsigned));
    SYM(sdl,void*,SDL_GL_CreateContext,(void*));
    SYM(sdl,void*,SDL_GL_GetProcAddress,(const char*));
    SYM(sdl,int,SDL_GL_SetSwapInterval,(int));
    SYM(sdl,void,SDL_GL_SwapWindow,(void*));
    SYM(sdl,void,SDL_PumpEvents,(void));
    SYM(sdl,void,SDL_GL_DeleteContext,(void*));
    SYM(sdl,void,SDL_DestroyWindow,(void*));
    SYM(sdl,void,SDL_Quit,(void));
    SYM(sdl,const char*,SDL_GetError,(void));
    if(SDL_Init(0x20)){printf("error init %.120s\n",SDL_GetError());return 2;}
    /* SDL_WINDOW_FULLSCREEN_DESKTOP | OPENGL | SHOWN */
    void *w=SDL_CreateWindow("Odin SDL",0,0,WIDTH,HEIGHT,0x1007);
    if(!w){printf("error window %.120s\n",SDL_GetError());return 3;}
    void *ctx=SDL_GL_CreateContext(w);
    if(!ctx){printf("error context %.120s\n",SDL_GetError());return 4;}
    void (*clear)(unsigned)=SDL_GL_GetProcAddress("glClear");
    void (*color)(float,float,float,float)=SDL_GL_GetProcAddress("glClearColor");
    const unsigned char* (*glstring)(unsigned)=SDL_GL_GetProcAddress("glGetString");
    if(!clear||!color||!glstring)return 5;
    const char *renderer=(const char*)glstring(0x1f01);
    printf("sdl driver=%.24s renderer=%.100s\n",SDL_GetCurrentVideoDriver(),renderer?renderer:"unavailable");
    fflush(stdout);
    SDL_GL_SetSwapInterval(1);
    for(int i=0;i<FRAMES;i++){
        SDL_PumpEvents();
        color(0.13f,0.27f+0.2f*i/FRAMES,0.45f,1);
        clear(0x4000);
        SDL_GL_SwapWindow(w);
        usleep(6000);
    }
    SDL_GL_DeleteContext(ctx);
    SDL_DestroyWindow(w);
    SDL_Quit();
    printf("sdl submitted=%d\n",FRAMES);
    return 0;
}
#endif
