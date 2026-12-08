// kof98-rust — the macOS presenter.
//
// Rust owns the board (src/capi.rs): it produces the arcade's native 320x224 RGBA frame. This file
// owns everything a desktop app needs around it: the window, a CAMetalLayer, the four upscaling
// filters as Metal shaders (gpu/filters.metal), a display-synchronised frame loop that can run at
// 120 Hz on a ProMotion display, keyboard input, and the key-binding settings window that writes
// ~/Library/Application Support/kof98-rust/config.json.
//
// Build: app/macos/build.sh (cargo staticlib + metal -> metallib + this file -> dist/macos).

#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#import <Metal/Metal.h>
#import <Carbon/Carbon.h>
#import <AVFAudio/AVFAudio.h>
#import <GameController/GameController.h>
#import <ImageIO/ImageIO.h>
#import <CoreGraphics/CoreGraphics.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <pthread.h>

// ---------------------------------------------------------------- Rust ABI (src/capi.rs)
typedef struct Kof98 Kof98;
Kof98 *kof98_create(const char *roms);
void kof98_free(Kof98 *ctx);
int kof98_native_width(void);
int kof98_native_height(void);
int kof98_render_native(Kof98 *ctx, uint8_t *out);
void kof98_set_pad(Kof98 *ctx, uint16_t bits);
uint64_t kof98_frame_count(Kof98 *ctx);
int kof98_audio_second(Kof98 *ctx, int16_t *out);
int kof98_audio_selftest(Kof98 *ctx, int16_t *out);
int kof98_audio_render(Kof98 *ctx, int16_t *out, int frames);
int kof98_audio_idle(Kof98 *ctx);
const char *kof98_idle_reason(Kof98 *ctx);
void kof98_set_speed(Kof98 *ctx, float speed);
float kof98_speed(Kof98 *ctx);
int kof98_cartridge(Kof98 *ctx);   // 0 = KOF '98, 1 = KOF '97

// ---------------------------------------------------------------- uniforms (gpu/filters.metal)
typedef struct {
    float source_size[2];
    float picture_size[2];
    float drawable_size[2];
    uint32_t filter;
    uint32_t linear_light;
} Uniforms;

// The MVS port bits, active low: set = released.
enum {
    PAD_UP = 1 << 0, PAD_DOWN = 1 << 1, PAD_LEFT = 1 << 2, PAD_RIGHT = 1 << 3,
    PAD_A = 1 << 4, PAD_B = 1 << 5, PAD_C = 1 << 6, PAD_D = 1 << 7,
    PAD_START = 1 << 8, PAD_COIN = 1 << 9,
    // The front-end's "+/-" pair (the in-game options screen), the same two bits the ACA build asks for.
    PAD_MENU_PLUS = 1 << 10, PAD_MENU_MINUS = 1 << 11,
};

// The actions a player can bind. Order defines the settings window's rows.
typedef NS_ENUM(NSInteger, KofAction) {
    ActionUp, ActionDown, ActionLeft, ActionRight,
    ActionA, ActionB, ActionC, ActionD,
    ActionStart, ActionCoin, ActionMenuOpen, ActionMenuClose, ActionCount
};

static NSString *const kActionNames[ActionCount] = {
    @"Up", @"Down", @"Left", @"Right", @"A (punch)", @"B (kick)", @"C (heavy punch)", @"D (heavy kick)",
    @"Start", @"Coin", @"Menu open ( + )", @"Menu close ( - )",
};

// Defaults follow the arcade pad the C port documents (games/kof/runtime/input.c):
//   W A S D directions, U I O P = A B C D, 2 = coin, 3 = start, 4 / '-' = options, '=' = '+'
static const unsigned short kDefaultKeys[ActionCount] = {
    kVK_ANSI_W, kVK_ANSI_S, kVK_ANSI_A, kVK_ANSI_D,
    kVK_ANSI_U, kVK_ANSI_I, kVK_ANSI_O, kVK_ANSI_P,
    kVK_ANSI_3, kVK_ANSI_2, kVK_ANSI_Equal, kVK_ANSI_Minus,
};

static const uint16_t kActionBits[ActionCount] = {
    PAD_UP, PAD_DOWN, PAD_LEFT, PAD_RIGHT, PAD_A, PAD_B, PAD_C, PAD_D,
    PAD_START, PAD_COIN, PAD_MENU_PLUS, PAD_MENU_MINUS,
};

// Keys that are not rebindable because they express more than one action at once, or are aliases of one.
// 8 = A+B+C, 9 = all four, '4' and the keypad pair are the aliases the C port uses.
static const struct { unsigned short key; uint16_t bits; } kFixedKeys[] = {
    { kVK_ANSI_8, PAD_A | PAD_B | PAD_C },
    { kVK_ANSI_9, PAD_A | PAD_B | PAD_C | PAD_D },
    { kVK_ANSI_KeypadPlus, PAD_MENU_PLUS },
    { kVK_ANSI_KeypadMinus, PAD_MENU_MINUS },
    { kVK_Escape, PAD_MENU_MINUS },
};
static const size_t kFixedKeyCount = sizeof kFixedKeys / sizeof *kFixedKeys;

// ---------------------------------------------------------------- game controllers
//
// Any controller macOS exposes through GameController works (Switch Pro Controller, Joy-Cons, Xbox/PS pads,
// MFi). Mapping follows the arcade panel: A/B/X/Y -> A/B/C/D, the Menu button (Switch "+") opens the front-end
// options screen, Options (Switch "-") opens the other one, shoulders add a coin / press start, and the left
// stick or the d-pad walks. Returns an active-low mask so the caller can AND it straight onto the keyboard's.
static uint16_t gamepadBits(void) {
    uint16_t bits = 0xFFFF;
    for (GCController *pad in GCController.controllers) {
        GCExtendedGamepad *g = pad.extendedGamepad;
        if (!g) {
            // A micro gamepad (Siri Remote style) has no shoulder buttons; treat it as the same face layout.
            GCMicroGamepad *m = pad.microGamepad;
            if (!m) continue;
            if (m.dpad.up.pressed)    bits &= (uint16_t)~PAD_UP;
            if (m.dpad.down.pressed)  bits &= (uint16_t)~PAD_DOWN;
            if (m.dpad.left.pressed)  bits &= (uint16_t)~PAD_LEFT;
            if (m.dpad.right.pressed) bits &= (uint16_t)~PAD_RIGHT;
            if (m.buttonA.pressed)    bits &= (uint16_t)~PAD_A;
            if (m.buttonX.pressed)    bits &= (uint16_t)~PAD_B;
            if (m.buttonMenu.pressed) bits &= (uint16_t)~PAD_MENU_PLUS;
            continue;
        }
        if (g.dpad.up.pressed)    bits &= (uint16_t)~PAD_UP;
        if (g.dpad.down.pressed)  bits &= (uint16_t)~PAD_DOWN;
        if (g.dpad.left.pressed)  bits &= (uint16_t)~PAD_LEFT;
        if (g.dpad.right.pressed) bits &= (uint16_t)~PAD_RIGHT;
        if (g.buttonA.pressed)    bits &= (uint16_t)~PAD_A;
        if (g.buttonB.pressed)    bits &= (uint16_t)~PAD_B;
        if (g.buttonX.pressed)    bits &= (uint16_t)~PAD_C;
        if (g.buttonY.pressed)    bits &= (uint16_t)~PAD_D;
        if (g.leftShoulder.pressed)  bits &= (uint16_t)~PAD_COIN;
        if (g.rightShoulder.pressed) bits &= (uint16_t)~PAD_START;
        if (g.buttonMenu.pressed)    bits &= (uint16_t)~PAD_MENU_PLUS;
        if (g.buttonOptions.pressed) bits &= (uint16_t)~PAD_MENU_MINUS;
        if (g.buttonHome.pressed)    bits &= (uint16_t)~(PAD_START | PAD_COIN);
        // Stick as directions past a dead zone, so a Switch stick works the same as the d-pad.
        const float dz = 0.5f;
        float lx = g.leftThumbstick.xAxis.value, ly = g.leftThumbstick.yAxis.value;
        if (lx < -dz) bits &= (uint16_t)~PAD_LEFT;
        if (lx >  dz) bits &= (uint16_t)~PAD_RIGHT;
        if (ly >  dz) bits &= (uint16_t)~PAD_UP;
        if (ly < -dz) bits &= (uint16_t)~PAD_DOWN;
    }
    return bits;
}

// The bundle says which cartridge this app is: `org.portablekof97.rust` is the '97 app, anything else is '98.
// Everything per-app (support folder, log, key bindings, default ROM folder) and the cartridge preference follow
// from it, so the two apps never share state or load each other's ROM set.
static BOOL bundleIsKof97(void) {
    return [NSBundle.mainBundle.bundleIdentifier containsString:@"kof97"] ? YES : NO;
}
static NSString *supportName(void) {
    return bundleIsKof97() ? @"kof97-rust" : @"kof98-rust";
}
static NSString *supportPath(void) {
    NSString *dir = [NSSearchPathForDirectoriesInDomains(NSApplicationSupportDirectory, NSUserDomainMask, YES).firstObject
        stringByAppendingPathComponent:supportName()];
    [NSFileManager.defaultManager createDirectoryAtPath:dir withIntermediateDirectories:YES attributes:nil error:nil];
    return dir;
}

static NSString *configPath(void) {
    return [supportPath() stringByAppendingPathComponent:@"config.json"];
}

/// A view whose backing layer is a CAMetalLayer.
///
/// Assigning `view.layer = [CAMetalLayer layer]` and then `wantsLayer = YES` does not work: AppKit
/// creates the backing layer when `wantsLayer` is set and the hand-made layer is not the one that
/// gets displayed, so every frame was drawn into a layer nobody composited — a black window with a
/// live title bar, which is exactly what was reported. Overriding `+layerClass` is the supported way.
@interface KofMetalView : NSView
@property(nonatomic, weak) id owner;
@end

@implementation KofMetalView
+ (Class)layerClass { return CAMetalLayer.class; }
// Accept keyboard focus, and forward keys to the app. The app also installs a local event monitor
// (which works even when nothing in this window is first responder), so this is only the tidy path.
- (BOOL)acceptsFirstResponder { return YES; }
- (BOOL)becomeFirstResponder { return YES; }
- (void)keyDown:(NSEvent *)event { if ([self.owner respondsToSelector:@selector(keyDown:)]) [self.owner keyDown:event]; }
- (void)keyUp:(NSEvent *)event { if ([self.owner respondsToSelector:@selector(keyUp:)]) [self.owner keyUp:event]; }
@end

@interface KofRenderer : NSObject
@property(nonatomic, strong) CAMetalLayer *layer;
@property(nonatomic, strong) id<MTLDevice> device;
@property(nonatomic, strong) id<MTLCommandQueue> queue;
@property(nonatomic, strong) id<MTLRenderPipelineState> pipeline;
@property(nonatomic, strong) id<MTLTexture> source;
@property(nonatomic, strong) id<MTLSamplerState> sampler;
@property(nonatomic, assign) Kof98 *game;
@property(nonatomic, assign) uint32_t filter;
@property(nonatomic, assign) BOOL linearLight;
@property(nonatomic, assign) uint16_t padHeld;      // bits currently held (inverted on the wire)
@property(nonatomic, assign) NSSize drawableSize;
@end

@implementation KofRenderer {
    NSMutableData *_frame;
}

- (instancetype)initWithDevice:(id<MTLDevice>)device metallib:(NSURL *)metallib game:(Kof98 *)game {
    if ((self = [super init])) {
        _device = device;
        _game = game;
        // 2 = lanczos3, the reference-quality filter the CPU path is checked against;
        // KOF98_FILTER overrides it (tests use 9, the uv probe, and 0..3 the real filters).
        _filter = getenv("KOF98_FILTER") ? (uint32_t)atoi(getenv("KOF98_FILTER")) : 2;
        _linearLight = YES;
        _queue = [device newCommandQueue];
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithURL:metallib error:&error];
        if (!library) {
            fprintf(stderr, "kof98-rust: cannot load %s: %s\n",
                    metallib.path.UTF8String, error.localizedDescription.UTF8String);
            return nil;
        }
        MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
        desc.vertexFunction = [library newFunctionWithName:@"fullscreen_vertex"];
        desc.fragmentFunction = [library newFunctionWithName:@"kof98_fragment"];
        desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
        _pipeline = [device newRenderPipelineStateWithDescriptor:desc error:&error];
        if (!_pipeline) {
            fprintf(stderr, "kof98-rust: pipeline: %s\n", error.localizedDescription.UTF8String);
            return nil;
        }
        int w = kof98_native_width(), h = kof98_native_height();
        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                      width:(NSUInteger)w
                                                                                     height:(NSUInteger)h
                                                                                  mipmapped:NO];
        td.usage = MTLTextureUsageShaderRead;
        _source = [device newTextureWithDescriptor:td];
        MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
        sd.minFilter = MTLSamplerMinMagFilterNearest;
        sd.magFilter = MTLSamplerMinMagFilterNearest;
        sd.sAddressMode = MTLSamplerAddressModeClampToEdge;
        sd.tAddressMode = MTLSamplerAddressModeClampToEdge;
        _sampler = [device newSamplerStateWithDescriptor:sd];
        _frame = [NSMutableData dataWithLength:(NSUInteger)(w * h * 4)];
    }
    return self;
}

/// Advance the board by one frame and upload the result as the source texture.
- (BOOL)uploadFrame {
    int w = kof98_native_width(), h = kof98_native_height();
    if (kof98_render_native(_game, (uint8_t *)_frame.mutableBytes) != 0) {
        return NO;
    }
    [_source replaceRegion:MTLRegionMake2D(0, 0, (NSUInteger)w, (NSUInteger)h)
               mipmapLevel:0
                 withBytes:_frame.bytes
               bytesPerRow:(NSUInteger)(w * 4)];
    return YES;
}

/// Upload the frame already in `_frame`, without advancing the board.
///
/// The display link runs at the panel's rate (up to 120 Hz on ProMotion), while the arcade runs at
/// 59.19 Hz. Ticking the board once per *display* refresh made the game run at double speed on a
/// 120 Hz panel; the presenter now advances the board on its own 59.19 Hz clock and re-presents the
/// last board frame in between.
- (void)uploadCached {
    int w = kof98_native_width(), h = kof98_native_height();
    [_source replaceRegion:MTLRegionMake2D(0, 0, (NSUInteger)w, (NSUInteger)h)
               mipmapLevel:0
                 withBytes:_frame.bytes
               bytesPerRow:(NSUInteger)(w * 4)];
}

/// Encode one full-screen pass into `target`. Used by the window draw *and* by the offscreen
/// capture, so a screenshot exercises exactly the path the display uses.
- (id<MTLCommandBuffer>)encodeInto:(id<MTLTexture>)target {
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = target;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    id<MTLCommandBuffer> command = [_queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];

    const int w = kof98_native_width(), h = kof98_native_height();
    float dw = (float)target.width, dh = (float)target.height;
    // The 10:7 arcade picture, letterboxed inside the target (Scaling::destination_rect) **with a small
    // inset**. Without it the picture's last scanline sits exactly on the window's bottom edge, so the
    // game's bottom HUD row looks clipped by the frame (reported as "the bottom edge is cut off"); the
    // frame is always complete — it was flush, not cropped.
    const float kInset = 0.02f;                      // 2% of the drawable on every side
    float availW = dw * (1.0f - 2.0f * kInset);
    float availH = dh * (1.0f - 2.0f * kInset);
    float srcAspect = (float)w / (float)h;
    float pw = availH * srcAspect, ph = availH;
    if (pw > availW) {
        pw = availW;
        ph = availW / srcAspect;
    }
    Uniforms u = {{(float)w, (float)h}, {pw, ph}, {dw, dh}, _filter, _linearLight ? 1u : 0u};
    {   static int logged;
        if (!logged) { logged = 1;
            fprintf(stderr, "kof98-rust: first pass src %dx%d -> target %.0fx%.0f, picture %.0fx%.0f "
                            "(filter %u, linear light %u)\n",
                    w, h, dw, dh, pw, ph, _filter, (unsigned)(_linearLight ? 1 : 0));
        }
    }
    [encoder setRenderPipelineState:_pipeline];
    [encoder setFragmentTexture:_source atIndex:0];
    [encoder setFragmentBytes:&u length:sizeof u atIndex:0];
    [encoder setFragmentSamplerState:_sampler atIndex:0];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding];
    return command;
}

- (void)draw {
    [self uploadCached];
    id<CAMetalDrawable> drawable = [_layer nextDrawable];
    if (!drawable) {
        return;
    }
    id<MTLCommandBuffer> command = [self encodeInto:drawable.texture];
    [command presentDrawable:drawable];
    [command commit];
}

/// Render one frame offscreen and write it as a PNG. This needs no screen-recording permission and
/// goes through the same encoder, so it is the screenshot that can prove the picture is real.
- (BOOL)capture:(NSString *)path {
    [self uploadFrame];
    NSUInteger w = (NSUInteger)(_drawableSize.width * _layer.contentsScale);
    NSUInteger h = (NSUInteger)(_drawableSize.height * _layer.contentsScale);
    if (w < 16 || h < 16) {
        w = 1280;
        h = 800;
    }
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                               width:w height:h mipmapped:NO];
    d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModeManaged;
    id<MTLTexture> target = [_device newTextureWithDescriptor:d];
    if (!target) {
        return NO;
    }
    id<MTLCommandBuffer> command = [self encodeInto:target];
    // A .managed texture must be synchronised back to CPU-visible memory before getBytes, or the
    // read returns the stale (zero) contents and every screenshot comes out black even though the
    // GPU drew the frame correctly.
    id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
    [blit synchronizeResource:target];
    [blit endEncoding];
    [command commit];
    [command waitUntilCompleted];

    NSMutableData *rgba = [NSMutableData dataWithLength:w * h * 4];
    [target getBytes:rgba.mutableBytes bytesPerRow:w * 4 fromRegion:MTLRegionMake2D(0, 0, w, h) mipmapLevel:0];
    // BGRA -> RGBA for the PNG writer.
    uint8_t *px = (uint8_t *)rgba.mutableBytes;
    for (NSUInteger i = 0; i < w * h; i++) {
        uint8_t b = px[i * 4], r = px[i * 4 + 2];
        px[i * 4] = r;
        px[i * 4 + 2] = b;
    }
    CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
    CGContextRef ctx = CGBitmapContextCreate(px, w, h, 8, w * 4, space, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
    CGImageRef image = CGBitmapContextCreateImage(ctx);
    NSURL *url = [NSURL fileURLWithPath:path];
    CGImageDestinationRef dest = CGImageDestinationCreateWithURL((__bridge CFURLRef)url, (__bridge CFStringRef)@"public.png", 1, NULL);
    BOOL ok = NO;
    if (dest && image) {
        CGImageDestinationAddImage(dest, image, NULL);
        ok = CGImageDestinationFinalize(dest);
    }
    if (dest) CFRelease(dest);
    if (image) CGImageRelease(image);
    if (ctx) CGContextRelease(ctx);
    CGColorSpaceRelease(space);
    fprintf(stderr, "kof98-rust: screenshot %s %s (%lux%lu)\n", ok ? "wrote" : "FAILED", path.UTF8String,
            (unsigned long)w, (unsigned long)h);
    return ok;
}

- (void)resize:(NSSize)size scale:(CGFloat)scale {
    _drawableSize = size;
    _layer.contentsScale = scale;
    _layer.frame = NSMakeRect(0, 0, size.width, size.height);
    _layer.drawableSize = NSMakeSize(size.width * scale, size.height * scale);
}
@end

// ---------------------------------------------------------------- audio
//
// The presenter plays whatever the Rust side produces. While the board is idle (no system ROM) that
// is `kof98_audio_selftest` — an SSG arpeggio over a quiet ADPCM-A bed from the cartridge — so the
// sound path (chip -> mixer -> 48 kHz stereo -> CoreAudio) is audible end to end instead of silent.
@interface KofAudio : NSObject
@property(nonatomic, strong) AVAudioEngine *engine;
@property(nonatomic, strong) AVAudioSourceNode *source;
@property(nonatomic, assign) Kof98 *game;
@property(nonatomic, assign) BOOL usingSelfTest;
- (void)startWithGame:(Kof98 *)game;
/// Push one board frame's worth of audio. Called from the presenter's own frame tick; renders the live
/// board when the cartridge is running, and the self-test tone while the board is idle.
- (void)pump;
- (void)stop;
@end

@implementation KofAudio {
    // Interleaved 48 kHz stereo, 16-bit, in a ring the render callback drains. The board is advanced on
    // the main thread, so the producer side is single-threaded; a small mutex is enough and keeps the
    // callback simple.
    int16_t *_ring;
    NSUInteger _ringFrames;      // capacity in frames
    NSUInteger _writePos;        // frames written (monotonic)
    NSUInteger _readPos;         // frames read (monotonic)
    pthread_mutex_t _lock;
    // The self-test tone, rendered once and looped while the board is idle.
    int16_t *_tone;
    NSUInteger _toneFrames;
    NSUInteger _tonePos;
    uint64_t _pumpedFrames;
    int _peakSinceLog;
}

- (void)startWithGame:(Kof98 *)game {
    _game = game;
    pthread_mutex_init(&_lock, NULL);
    _ringFrames = 48000;                       // 1 s of slack
    _ring = calloc(_ringFrames * 2, sizeof(int16_t));
    _toneFrames = 48000;
    _tone = calloc(_toneFrames * 2, sizeof(int16_t));
    if (!_ring || !_tone) {
        fprintf(stderr, "kof98-rust: audio buffers could not be allocated\n");
        return;
    }
    if (kof98_audio_selftest(game, _tone) != 0) {
        fprintf(stderr, "kof98-rust: audio self-test produced nothing\n");
        return;
    }
    // The self-test is rendered at unity; the board's own mix is usually much quieter, so the tone is
    // scaled down to its level to avoid a jarring jump when the cartridge starts making sound.
    for (NSUInteger i = 0; i < _toneFrames * 2; i++) {
        _tone[i] = (int16_t)(_tone[i] * 0.25f);
    }

    // float32 non-interleaved is what AVAudioEngine converts most reliably; int16 interleaved buffers
    // through an AVAudioPlayerNode were the reason the app was silent.
    AVAudioFormat *format = [[AVAudioFormat alloc] initWithCommonFormat:AVAudioPCMFormatFloat32
                                                            sampleRate:48000
                                                              channels:2
                                                           interleaved:NO];
    __block int16_t *ring = _ring;
    __block NSUInteger ringFrames = _ringFrames;
    KofAudio *audio = self;
    _source = [[AVAudioSourceNode alloc] initWithFormat:format
                                          renderBlock:^OSStatus(BOOL *isSilence,
                                                                const AudioTimeStamp *timestamp,
                                                                AVAudioFrameCount frameCount,
                                                                AudioBufferList *output) {
        float *left = (float *)output->mBuffers[0].mData;
        float *right = output->mNumberBuffers > 1 ? (float *)output->mBuffers[1].mData : left;
        NSUInteger produced = 0;
        pthread_mutex_lock(&audio->_lock);
        while (produced < frameCount && audio->_readPos < audio->_writePos) {
            NSUInteger slot = audio->_readPos % ringFrames;
            left[produced] = ring[slot * 2] / 32768.0f;
            if (output->mNumberBuffers > 1) {
                right[produced] = ring[slot * 2 + 1] / 32768.0f;
            }
            audio->_readPos++;
            produced++;
        }
        pthread_mutex_unlock(&audio->_lock);
        for (; produced < frameCount; produced++) {
            left[produced] = 0.0f;
            if (output->mNumberBuffers > 1) right[produced] = 0.0f;
        }
        *isSilence = NO;
        return noErr;
    }];

    _engine = [AVAudioEngine new];
    [_engine attachNode:_source];
    [_engine connect:_source to:_engine.mainMixerNode format:format];
    _engine.mainMixerNode.outputVolume = 1.0f;
    [_engine prepare];
    NSError *error = nil;
    if (![_engine startAndReturnError:&error]) {
        fprintf(stderr, "kof98-rust: audio engine: %s\n", error.localizedDescription.UTF8String);
        return;
    }
    // Prime ~100 ms so the first callback does not starve.
    for (int i = 0; i < 6; i++) [self pump];
    AVAudioFormat *outFormat = [_engine.outputNode outputFormatForBus:0];
    fprintf(stderr, "kof98-rust: audio out %.0f Hz, %u ch, engine running=%d\n",
            outFormat.sampleRate, outFormat.channelCount, _engine.isRunning);
}

- (void)pump {
    if (!_game || !_ring) return;
    const NSUInteger frames = 811;              // 48000 / 59.19, one board frame
    if (_writePos - _readPos + frames > _ringFrames) {
        // The device is behind; drop this slice rather than block. Count it: repeated drops are
        // audible as clicks/buzz, so "how often" has to be a number.
        static uint64_t drops = 0;
        if (++drops <= 5 || drops % 200 == 0) {
            fprintf(stderr, "kof98-rust: audio ring overrun, dropped slice #%llu (fill %lu of %lu)\n",
                    (unsigned long long)drops,
                    (unsigned long)(_writePos - _readPos), (unsigned long)_ringFrames);
        }
        return;
    }
    int16_t slice[811 * 2];
    BOOL forceTone = 0;
    const char *mode = getenv("KOF98_AUDIO");
    if (mode && strcmp(mode, "selftest") == 0) forceTone = 1;
    BOOL idle = forceTone || kof98_audio_idle(_game) != 0;
    if (idle) {
        for (NSUInteger i = 0; i < frames; i++) {
            slice[i * 2] = _tone[_tonePos * 2];
            slice[i * 2 + 1] = _tone[_tonePos * 2 + 1];
            _tonePos = (_tonePos + 1) % _toneFrames;
        }
        if (!_usingSelfTest) {
            _usingSelfTest = YES;
            fprintf(stderr, "kof98-rust: audio: board idle, playing the self-test tone\n");
        }
    } else {
        if (kof98_audio_render(_game, slice, (int)frames) != 0) return;
        if (_usingSelfTest) {
            _usingSelfTest = NO;
            fprintf(stderr, "kof98-rust: audio: streaming the board's own output\n");
        }
    }
    pthread_mutex_lock(&_lock);
    for (NSUInteger i = 0; i < frames; i++) {
        NSUInteger slot = (_writePos + i) % _ringFrames;
        _ring[slot * 2] = slice[i * 2];
        _ring[slot * 2 + 1] = slice[i * 2 + 1];
    }
    _writePos += frames;
    pthread_mutex_unlock(&_lock);
    _pumpedFrames += frames;
    // Track the interval peak: the board's mix is sparse (the CLI measures ~0.1% non-zero samples), so an
    // RMS of one 811-sample slice is almost always 0 and says nothing.
    for (NSUInteger i = 0; i < frames * 2; i++) {
        int v = slice[i] < 0 ? -slice[i] : slice[i];
        if (v > _peakSinceLog) _peakSinceLog = v;
    }
    if (_pumpedFrames == frames) {
        fprintf(stderr, "kof98-rust: audio first slice: %s, peak %d\n",
                _usingSelfTest ? "self-test" : "board", _peakSinceLog);
    }
    // Every ~2 s, say the loudest sample since the last report: "no sound" then has a number attached,
    // and a sparse one-off blip is visible instead of being averaged away.
    if (_pumpedFrames % (frames * 119) == 0) {
        fprintf(stderr, "kof98-rust: audio %s peak %d at %.1f s\n",
                _usingSelfTest ? "self-test" : "board",
                _peakSinceLog, (double)_pumpedFrames / 48000.0);
        _peakSinceLog = 0;
    }
}

- (void)stop {
    [_engine stop];
    _engine = nil;
    _source = nil;
}

@end

// ---------------------------------------------------------------- settings window
@class KofSettings;

/// The settings window's content view: it exists only to receive the "press a key" event and hand
/// it to the settings object (an NSResponder chain needs an actual view).
@interface KofKeyView : NSView
@property(nonatomic, weak) KofSettings *owner;
@end

@interface KofSettings : NSResponder <NSWindowDelegate>
@property(nonatomic, strong) NSWindow *window;
@property(nonatomic, strong) NSMutableArray<NSButton *> *buttons;
@property(nonatomic, assign) NSInteger capturing;   // -1 when idle
/// Presentation options the app applies every frame.
@property(nonatomic, assign) uint32_t filter;
@property(nonatomic, assign) BOOL linearLight;
@property(nonatomic, assign) float speed;
- (unsigned short)keyFor:(NSInteger)action;
- (void)handleKey:(NSEvent *)event;
@end

@implementation KofSettings {
    unsigned short _keys[ActionCount];
}

- (instancetype)init {
    if ((self = [super init])) {
        _buttons = [NSMutableArray array];
        _capturing = -1;
        _filter = 2;
        _linearLight = YES;
        _speed = 1.0f;
        for (NSInteger i = 0; i < ActionCount; i++) {
            _keys[i] = kDefaultKeys[i];
        }
        [self load];
    }
    return self;
}

/// Bumped whenever the *default* bindings change. A file written by an older build holds the old defaults
/// (J/K/U/I, Return, Tab) and, because `load` applies every stored key, it silently overrode the new ones —
/// which is why 2 (coin) and 3 (start) did nothing even after the board-side fix. Older files are ignored
/// and rewritten.
static const NSInteger kConfigVersion = 2;

- (void)load {
    NSData *data = [NSData dataWithContentsOfFile:configPath()];
    if (!data) {
        return;
    }
    id json = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (![json isKindOfClass:NSDictionary.class]) {
        return;
    }
    NSInteger version = [json[@"version"] isKindOfClass:NSNumber.class] ? [json[@"version"] integerValue] : 0;
    if (version != kConfigVersion) {
        fprintf(stderr, "kof98-rust: config.json is version %ld, expected %ld — using the new defaults\n",
                (long)version, (long)kConfigVersion);
        [self save];   // migrate: write the current defaults/bindings back in the new shape
        return;
    }
    NSDictionary *bindings = json[@"bindings"];
    for (NSInteger i = 0; i < ActionCount; i++) {
        NSNumber *code = bindings[kActionNames[i]];
        if ([code isKindOfClass:NSNumber.class]) {
            _keys[i] = (unsigned short)code.unsignedShortValue;
        }
    }
    NSNumber *filter = json[@"filter"];
    if ([filter isKindOfClass:NSNumber.class]) {
        _filter = (uint32_t)filter.unsignedIntValue & 3u;
    }
    NSNumber *linear = json[@"linear_light"];
    if ([linear isKindOfClass:NSNumber.class]) {
        _linearLight = linear.boolValue;
    }
}

- (void)save {
    NSMutableDictionary *bindings = [NSMutableDictionary dictionary];
    for (NSInteger i = 0; i < ActionCount; i++) {
        bindings[kActionNames[i]] = @(_keys[i]);
    }
    NSDictionary *json = @{@"version": @(kConfigVersion), @"bindings": bindings,
                           @"filter": @(_filter), @"linear_light": @(_linearLight)};
    NSData *data = [NSJSONSerialization dataWithJSONObject:json options:NSJSONWritingPrettyPrinted error:nil];
    [data writeToFile:configPath() atomically:YES];
    fprintf(stderr, "kof98-rust: settings saved to %s\n", configPath().UTF8String);
}

- (NSString *)nameFor:(unsigned short)code {
    if (code == kVK_Return) return @"Return";
    if (code == kVK_Tab) return @"Tab";
    if (code == kVK_Space) return @"Space";
    if (code == kVK_Shift) return @"Shift";
    if (code == kVK_Control) return @"Control";
    if (code == kVK_Option) return @"Option";
    if (code == kVK_ANSI_KeypadEnter) return @"Keypad Enter";
    TISInputSourceRef source = TISCopyCurrentKeyboardLayoutInputSource();
    // `TISGetInputSourceProperty` returns a property the caller does **not** own, and it is not always
    // a `CFData` (an input source without a Unicode layout yields something else). Passing that to
    // `CFDataGetBytePtr` without a type check traps in `__CF_IS_OBJC`, which is what crashed the
    // settings window on this machine; releasing it is wrong too, because it is not ours.
    CFTypeRef prop = source ? TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) : NULL;
    NSString *name = nil;
    if (prop && CFGetTypeID(prop) == CFDataGetTypeID()) {
        const UCKeyboardLayout *keys = (const UCKeyboardLayout *)CFDataGetBytePtr((CFDataRef)prop);
        UInt32 deadKey = 0;
        UniChar chars[4];
        UniCharCount count = 0;
        if (keys && UCKeyTranslate(keys, code, kUCKeyActionDisplay, 0, LMGetKbdType(), 0, &deadKey, 4, &count, chars) == noErr && count > 0) {
            name = [NSString stringWithCharacters:chars length:count].uppercaseString;
        }
    }
    if (source) CFRelease(source);
    return name ?: [NSString stringWithFormat:@"key %d", code];
}

- (void)buildWindow {
    NSRect frame = NSMakeRect(0, 0, 460, 150 + ActionCount * 34 + 44);
    _window = [[NSWindow alloc] initWithContentRect:frame
                                          styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable
                                            backing:NSBackingStoreBuffered
                                              defer:NO];
    _window.title = [NSString stringWithFormat:@"%@ — Key Bindings", supportName()];
    _window.delegate = self;
    KofKeyView *content = [[KofKeyView alloc] initWithFrame:frame];
    content.owner = self;
    _window.contentView = content;
    [_buttons removeAllObjects];

    // ---- presentation: edge smoothness (filter), linear light, and the emulation speed.
    CGFloat top = frame.size.height - 28;
    NSTextField *head = [[NSTextField alloc] initWithFrame:NSMakeRect(20, top, 420, 20)];
    head.stringValue = @"Presentation";
    head.font = [NSFont boldSystemFontOfSize:13];
    head.bezeled = NO;
    head.editable = NO;
    head.drawsBackground = NO;
    head.selectable = NO;
    [content addSubview:head];

    NSTextField *filterLabel = [[NSTextField alloc] initWithFrame:NSMakeRect(20, top - 30, 150, 20)];
    filterLabel.stringValue = @"Edge smoothness";
    filterLabel.bezeled = NO;
    filterLabel.editable = NO;
    filterLabel.drawsBackground = NO;
    filterLabel.selectable = NO;
    [content addSubview:filterLabel];

    NSPopUpButton *filterPopup = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(180, top - 34, 260, 26) pullsDown:NO];
    [filterPopup addItemsWithTitles:@[@"Nearest (arcade pixels)", @"Bilinear", @"Lanczos-3 (reference)",
                                      @"Directional (edge-aware)"]];
    [filterPopup selectItemAtIndex:_filter];
    filterPopup.target = self;
    filterPopup.action = @selector(pickFilter:);
    [content addSubview:filterPopup];

    NSButton *linear = [[NSButton alloc] initWithFrame:NSMakeRect(20, top - 66, 300, 20)];
    [linear setButtonType:NSButtonTypeSwitch];
    linear.title = @"Filter in linear light (recommended)";
    linear.state = _linearLight ? NSControlStateValueOn : NSControlStateValueOff;
    linear.target = self;
    linear.action = @selector(toggleLinear:);
    [content addSubview:linear];

    NSTextField *speedLabel = [[NSTextField alloc] initWithFrame:NSMakeRect(20, top - 96, 150, 20)];
    speedLabel.stringValue = @"Run speed";
    speedLabel.bezeled = NO;
    speedLabel.editable = NO;
    speedLabel.drawsBackground = NO;
    speedLabel.selectable = NO;
    [content addSubview:speedLabel];

    NSPopUpButton *speedPopup = [[NSPopUpButton alloc] initWithFrame:NSMakeRect(180, top - 100, 260, 26) pullsDown:NO];
    [speedPopup addItemsWithTitles:@[@"0.5x (slow motion)", @"1.0x (arcade rate, 59.19 Hz)",
                                     @"1.5x", @"2.0x (fast)"]];
    [speedPopup selectItemAtIndex:1];
    speedPopup.target = self;
    speedPopup.action = @selector(pickSpeed:);
    [content addSubview:speedPopup];

    NSTextField *keysHead = [[NSTextField alloc] initWithFrame:NSMakeRect(20, top - 136, 420, 20)];
    keysHead.stringValue = @"Key bindings";
    keysHead.font = [NSFont boldSystemFontOfSize:13];
    keysHead.bezeled = NO;
    keysHead.editable = NO;
    keysHead.drawsBackground = NO;
    keysHead.selectable = NO;
    [content addSubview:keysHead];

    for (NSInteger i = 0; i < ActionCount; i++) {
        CGFloat y = top - 168 - (i + 1) * 34;
        NSTextField *label = [[NSTextField alloc] initWithFrame:NSMakeRect(20, y + 4, 240, 20)];
        label.stringValue = kActionNames[i];
        label.bezeled = NO;
        label.editable = NO;
        label.drawsBackground = NO;
        label.selectable = NO;
        [content addSubview:label];

        NSButton *button = [[NSButton alloc] initWithFrame:NSMakeRect(270, y, 170, 26)];
        button.bezelStyle = NSBezelStyleRounded;
        button.title = [self nameFor:_keys[i]];
        button.tag = i;
        button.target = self;
        button.action = @selector(beginCapture:);
        [content addSubview:button];
        [_buttons addObject:button];
    }
    NSButton *reset = [[NSButton alloc] initWithFrame:NSMakeRect(20, 12, 110, 26)];
    reset.title = @"Defaults";
    reset.bezelStyle = NSBezelStyleRounded;
    reset.target = self;
    reset.action = @selector(resetDefaults:);
    [content addSubview:reset];
    NSButton *done = [[NSButton alloc] initWithFrame:NSMakeRect(340, 12, 100, 26)];
    done.title = @"Done";
    done.bezelStyle = NSBezelStyleRounded;
    done.keyEquivalent = @"\r";
    done.target = self;
    done.action = @selector(close:);
    [content addSubview:done];
}

- (void)show {
    if (!_window) {
        [self buildWindow];
    }
    [_window center];
    [_window makeKeyAndOrderFront:nil];
}

- (void)close:(id)sender {
    (void)sender;
    [_window orderOut:nil];
}

- (void)beginCapture:(NSButton *)sender {
    _capturing = sender.tag;
    sender.title = @"press a key…";
    [_window makeFirstResponder:_window.contentView];
}

- (void)pickFilter:(NSPopUpButton *)sender {
    _filter = (uint32_t)sender.indexOfSelectedItem;
}

- (void)toggleLinear:(NSButton *)sender {
    _linearLight = sender.state == NSControlStateValueOn;
}

- (void)pickSpeed:(NSPopUpButton *)sender {
    static const float speeds[4] = { 0.5f, 1.0f, 1.5f, 2.0f };
    _speed = speeds[sender.indexOfSelectedItem & 3];
}

- (void)resetDefaults:(id)sender {
    (void)sender;
    for (NSInteger i = 0; i < ActionCount; i++) {
        _keys[i] = kDefaultKeys[i];
        _buttons[i].title = [self nameFor:_keys[i]];
    }
    [self save];
}

- (unsigned short)keyFor:(NSInteger)action {
    return _keys[action];
}

- (void)handleKey:(NSEvent *)event {
    if (_capturing < 0) {
        return;
    }
    _keys[_capturing] = event.keyCode;
    _buttons[_capturing].title = [self nameFor:event.keyCode];
    _capturing = -1;
    [self save];
}

@end

@implementation KofKeyView
- (BOOL)acceptsFirstResponder { return YES; }
- (void)keyDown:(NSEvent *)event {
    if (self.owner) {
        [self.owner handleKey:event];
    }
}
@end

// ---------------------------------------------------------------- app
@interface KofApp : NSObject <NSApplicationDelegate>
@property(nonatomic, strong) NSWindow *window;
@property(nonatomic, strong) KofRenderer *renderer;
@property(nonatomic, strong) KofSettings *settings;
@property(nonatomic, strong) CADisplayLink *link;
@property(nonatomic, assign) Kof98 *game;
@property(nonatomic, assign) NSTimeInterval lastReport;
@property(nonatomic, assign) uint64_t lastFrames;
@property(nonatomic, copy) NSString *cartName;
@property(nonatomic, strong) KofAudio *audio;
/// The `1` overlay: a semi-transparent panel with FPS, resolution, filter and the hotkey list.
@property(nonatomic, strong) NSView *hud;
@property(nonatomic, strong) NSTextField *hudText;
/// The local key monitor. It MUST be retained: `addLocalMonitorForEventsMatchingMask:` returns an object
/// that is removed when it is deallocated, so ignoring the return value silently disabled keyboard input
/// while `KOF98_KEYTEST` (which calls the handler directly) still worked.
@property(nonatomic, strong) id keyMonitor;
@end

@implementation KofApp {
    // Explicit ivar: a C array of BOOLs cannot be a synthesised property.
    // Raw key state, indexed by macOS virtual keycode. Holding the *keys* (rather than the actions) is what lets
    // one key mean several buttons (8 = A+B+C, 9 = all four) without special cases in the frame loop.
    BOOL _keys[128];
    // Wall clock for the board's own rate (59.19 Hz). 0 means "not started yet".
    double _nextBoardFrame;
}

- (void)applicationDidFinishLaunching:(NSNotification *)note {
    (void)note;
    NSString *roms = NSProcessInfo.processInfo.environment[@"KOF98_ROMS"];
    if (!roms.length) {
        NSArray *args = NSProcessInfo.processInfo.arguments;
        roms = args.count > 1 ? args[1] : nil;
    }
    if (!roms.length) {
        roms = [supportPath() stringByAppendingPathComponent:@"roms"];
    }
    // Crash log and diagnostics land next to the config, not in whatever the CWD happens to be.
    {
        NSString *support = supportPath();
        NSString *log = [support stringByAppendingPathComponent:@"log.txt"];
        setenv("KOF98_LOG", log.fileSystemRepresentation, 1);
        fprintf(stderr, "kof98-rust: log %s\n", log.UTF8String);
    }
    // Which cartridge this bundle is: the Rust side prefers it and only falls back to the other one.
    setenv("KOF_GAME", bundleIsKof97() ? "1" : "0", 1);
    _game = kof98_create(roms.fileSystemRepresentation);
    if (!_game) {
        NSAlert *alert = [NSAlert new];
        alert.messageText = @"No usable KOF '98 ROM set";
        alert.informativeText = [NSString stringWithFormat:
            @"kof98-rust needs your own ROM set (it ships none).\n\nLooked in:\n%@\n\n"
             "Drop the MAME kof98 files or the p1/m1/v1/s1/c1.bin repack there, or start the app with the "
             "directory as its first argument.", roms];
        [alert runModal];
        [NSApp terminate:nil];
        return;
    }

    NSRect frame = NSMakeRect(0, 0, 1280, 800);
    _window = [[NSWindow alloc] initWithContentRect:frame
                                          styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                                                    NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
                                            backing:NSBackingStoreBuffered
                                              defer:NO];
    _cartName = kof98_cartridge(_game) == 1 ? @"KOF '97" : @"KOF '98";
    _window.title = [NSString stringWithFormat:@"%@ — The King of Fighters %@ (4K)", supportName(), _cartName];
    _window.contentAspectRatio = NSMakeSize(16, 9);
    _window.backgroundColor = NSColor.blackColor;
    [_window center];
    _window.acceptsMouseMovedEvents = YES;

    // A CAMetalLayer as a *sublayer* of the view's backing layer: AppKit keeps ownership of the
    // backing layer (NSViewBackingLayer, not the +layerClass one on this SDK), so hosting the Metal
    // layer as a child is the arrangement it will not replace. The first attempt assigned
    // view.layer, and every frame went into a layer that was never composited (black window).
    KofMetalView *view = [[KofMetalView alloc] initWithFrame:_window.contentView.bounds];
    view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    view.wantsLayer = YES;
    _window.contentView = view;

    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    if (!device) {
        fprintf(stderr, "kof98-rust: no Metal device\n");
        [NSApp terminate:nil];
        return;
    }
    CAMetalLayer *layer = [CAMetalLayer layer];
    layer.frame = view.bounds;
    layer.autoresizingMask = kCALayerWidthSizable | kCALayerHeightSizable;
    layer.device = device;
    layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
    layer.framebufferOnly = NO;          // the offscreen screenshot path reads the same target
    layer.wantsExtendedDynamicRangeContent = NO;
    layer.contentsScale = _window.backingScaleFactor;
    layer.opaque = YES;
    [view.layer addSublayer:layer];
    fprintf(stderr, "kof98-rust: Metal device %s, layer %s hosted as a sublayer\n",
            device.name.UTF8String, NSStringFromClass([layer class]).UTF8String);

    NSURL *metallib = [NSBundle.mainBundle URLForResource:@"filters" withExtension:@"metallib"];
    if (!metallib) {
        metallib = [NSURL fileURLWithPath:[[NSFileManager.defaultManager.currentDirectoryPath
            stringByAppendingPathComponent:@"filters.metallib"] copy]];
    }
    fprintf(stderr, "kof98-rust: shaders %s\n", metallib.path.UTF8String);
    _renderer = [[KofRenderer alloc] initWithDevice:device metallib:metallib game:_game];
    if (!_renderer) {
        [NSApp terminate:nil];
        return;
    }
    _renderer.layer = layer;
    [_renderer resize:view.bounds.size scale:_window.backingScaleFactor];
    [self buildHud];
    [self layoutHud];

    _audio = [KofAudio new];
    [_audio startWithGame:_game];
    _settings = [KofSettings new];
    [self buildMenu];

    // KOF98_SHOT=<path>: write one frame from the real render path after a short delay. Used to
    // check the picture without a screen-recording permission (and by tests). KOF98_SHOT_AT=<seconds>
    // moves the capture later, which is how the BIOS boot stages are looked at one by one.
    // KOF98_SHOT_UI=<path>: the same moment, but the whole view tree (Metal layer + the `1` panel),
    // rendered by AppKit for the window itself — so an overlay can be checked without screen capture.
    {
        const char *shot = getenv("KOF98_SHOT");
        const char *shotui = getenv("KOF98_SHOT_UI");
        double after = 1.0;
        const char *at = getenv("KOF98_SHOT_AT");
        if (at && *at) { double v = atof(at); if (v > 0 && v < 600) after = v; }
        if (shot && *shot) {
            NSString *path = @(shot);
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(after * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
                [self->_renderer capture:path];
            });
        }
        if (shotui && *shotui) {
            NSString *path = @(shotui);
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(after * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
                NSView *v = self.window.contentView;
                NSRect r = v.bounds;
                NSBitmapImageRep *rep = [v bitmapImageRepForCachingDisplayInRect:r];
                if (!rep) { fprintf(stderr, "kof98-rust: UI shot: no bitmap rep\n"); return; }
                [v cacheDisplayInRect:r toBitmapImageRep:rep];
                NSData *png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                BOOL ok = png && [png writeToFile:path atomically:YES];
                fprintf(stderr, "kof98-rust: UI shot %s %s (%.0fx%.0f)\n", ok ? "wrote" : "FAILED",
                        path.UTF8String, r.size.width, r.size.height);
            });
        }
    }
    _lastReport = NSProcessInfo.processInfo.systemUptime;

    // Keyboard. The window's content view is a plain NSView, so nothing in the responder chain used to
    // accept key events: NSWindow took them, and KofApp (only a delegate) never saw one — which is why
    // 1 / 2 / 3 / 4 (and WASD, UIOP) did nothing. A local monitor sees every key delivered to this app
    // regardless of first responder; the view also forwards them (KofMetalView), and it is made first
    // responder for focus. Consume the event so AppKit does not beep.
    view.owner = self;
    [_window makeFirstResponder:view];
    _keyMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:(NSEventMaskKeyDown | NSEventMaskKeyUp)
                                                       handler:^NSEvent *(NSEvent *e) {
        if (e.type == NSEventTypeKeyDown) {
            [self keyDown:e];
        } else {
            [self keyUp:e];
        }
        return nil;
    }];

    // KOF98_KEYTEST="code:atSeconds:holdMs,...": press keys headlessly, through the same path a real key
    // takes, and log the resulting pad word (with KOF98_KEYLOG / this always logs the bits). Lets a coin +
    // start be checked without accessibility permissions.
    {
        const char *spec = getenv("KOF98_KEYTEST");
        if (spec && *spec) {
            NSString *s = @(spec);
            for (NSString *item in [s componentsSeparatedByString:@","]) {
                NSArray<NSString *> *f = [item componentsSeparatedByString:@":"];
                if (f.count < 2) continue;
                unsigned code = (unsigned)f[0].intValue;
                double at = f[1].doubleValue;
                double hold = f.count > 2 ? f[2].doubleValue : 300.0;
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(at * NSEC_PER_SEC)), dispatch_get_main_queue(), ^{
                    [self keyStateChanged:(unsigned short)code down:YES];
                    fprintf(stderr, "kof98-rust: KEYTEST key %u down\n", code);
                    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(hold * NSEC_PER_MSEC)), dispatch_get_main_queue(), ^{
                        [self keyStateChanged:(unsigned short)code down:NO];
                        fprintf(stderr, "kof98-rust: KEYTEST key %u up\n", code);
                    });
                });
            }
        }
    }
    _link = [view displayLinkWithTarget:self selector:@selector(step:)];
    // ProMotion: ask for the display's maximum, capped at 120 Hz. The renderer's job is to keep
    // the CPU frame under the display's budget; the GPU upscale costs a fraction of a millisecond.
    _link.preferredFrameRateRange = CAFrameRateRangeMake(60, 120, 120);
    [_link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    [_window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];

    // Game controllers: start discovery so a paired Switch Pro Controller / Joy-Cons / any HID pad shows up as soon
    // as it is awake, without the player opening Settings first. Polled in -step:, so there is no callback to keep.
    if (@available(macOS 10.15, *)) {
        [GCController startWirelessControllerDiscoveryWithCompletionHandler:nil];
    } else {
        [GCController startWirelessControllerDiscoveryWithCompletionHandler:nil];
    }
}

- (void)buildMenu {
    NSMenu *bar = [NSMenu new];
    NSMenuItem *appItem = [NSMenuItem new];
    [bar addItem:appItem];
    NSMenu *appMenu = [NSMenu new];
    NSString *name = NSProcessInfo.processInfo.processName;
    [appMenu addItemWithTitle:[NSString stringWithFormat:@"About %@", name] action:@selector(orderFrontStandardAboutPanel:) keyEquivalent:@""];
    [appMenu addItem:NSMenuItem.separatorItem];
    NSMenuItem *settingsItem = [[NSMenuItem alloc] initWithTitle:@"Settings… (filters, speed, keys)" action:@selector(openSettings:) keyEquivalent:@","];
    settingsItem.target = self;
    [appMenu addItem:settingsItem];
    [appMenu addItem:NSMenuItem.separatorItem];
    [appMenu addItemWithTitle:[NSString stringWithFormat:@"Quit %@", name] action:@selector(terminate:) keyEquivalent:@"q"];
    appItem.submenu = appMenu;

    NSMenuItem *viewItem = [NSMenuItem new];
    [bar addItem:viewItem];
    NSMenu *viewMenu = [[NSMenu alloc] initWithTitle:@"Filter"];
    for (NSUInteger i = 0; i < 4; i++) {
        NSString *title = @[@"Nearest (arcade pixels)", @"Bilinear", @"Lanczos-3 (reference)", @"Directional (edge-aware)"][i];
        NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:title action:@selector(pickFilter:) keyEquivalent:@""];
        item.tag = (NSInteger)i;
        item.target = self;
        [viewMenu addItem:item];
    }
    [viewMenu addItem:NSMenuItem.separatorItem];
    NSMenuItem *gammaItem = [[NSMenuItem alloc] initWithTitle:@"Filter in Linear Light" action:@selector(toggleGamma:) keyEquivalent:@"g"];
    gammaItem.target = self;
    gammaItem.state = NSControlStateValueOn;
    [viewMenu addItem:gammaItem];
    viewItem.submenu = viewMenu;
    NSApp.mainMenu = bar;
}

- (void)pickFilter:(NSMenuItem *)item {
    _renderer.filter = (uint32_t)item.tag;
}

- (void)toggleGamma:(NSMenuItem *)item {
    _renderer.linearLight = !_renderer.linearLight;
    item.state = _renderer.linearLight ? NSControlStateValueOn : NSControlStateValueOff;
}

- (void)openSettings:(id)sender {
    (void)sender;
    [_settings show];
}

- (void)step:(CADisplayLink *)link {
    (void)link;
    // The board runs at the arcade's own rate, not the display's: one board frame per 1/59.19 s, however
    // fast the panel refreshes. Ticking once per display refresh made the game 2x too fast at 120 Hz.
    const double kArcadeHz = 59.19;
    NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
    if (_nextBoardFrame == 0) {
        _nextBoardFrame = now;
    }
    if (now >= _nextBoardFrame) {
        [_renderer uploadFrame];
        // One board frame is 811 samples at 48 kHz; hand exactly that to the audio ring so the two
        // clocks stay locked.
        [_audio pump];
        _nextBoardFrame += 1.0 / kArcadeHz;
        // After a stall (window dragged, app suspended) do not try to catch up in a burst.
        if (now - _nextBoardFrame > 0.25) {
            _nextBoardFrame = now + 1.0 / kArcadeHz;
        }
    }
    // Rebuild the port bits from the held keys and the pad, every display frame: active low.
    uint16_t bits = 0xFFFF;
    for (NSInteger i = 0; i < ActionCount; i++) {
        unsigned short k = [_settings keyFor:i];
        if (k < 128 && _keys[k]) {
            bits &= (uint16_t)~kActionBits[i];
        }
    }
    for (size_t i = 0; i < kFixedKeyCount; i++) {
        unsigned short k = kFixedKeys[i].key;
        if (k < 128 && _keys[k]) {
            bits &= (uint16_t)~kFixedKeys[i].bits;
        }
    }
    bits &= gamepadBits();
    kof98_set_pad(_game, bits);
    if (getenv("KOF98_KEYLOG")) {
        static uint16_t last;
        if (bits != last) {
            last = bits;
            fprintf(stderr, "kof98-rust: pad bits %#06x (pressed:%s%s%s%s)\n", bits,
                    (bits & PAD_COIN) ? "" : " coin", (bits & PAD_START) ? "" : " start",
                    (bits & PAD_MENU_PLUS) ? "" : " plus", (bits & PAD_MENU_MINUS) ? "" : " minus");
        }
    }
    if (_settings) {
        _renderer.filter = _settings.filter;
        _renderer.linearLight = _settings.linearLight;
        kof98_set_speed(_game, _settings.speed);
    }
    // Present every display frame; the source texture already holds the newest board frame.
    [_renderer draw];

    NSTimeInterval nowReport = NSProcessInfo.processInfo.systemUptime;
    if (nowReport - _lastReport > 1.0) {
        uint64_t frames = kof98_frame_count(_game);
        double fps = (double)(frames - _lastFrames) / (nowReport - _lastReport);
        _lastFrames = frames;
        _lastReport = nowReport;
        const char *idle = kof98_idle_reason(_game);
        _window.title = [NSString stringWithFormat:@"%@ — %@ — %@ — %.2fx — %.0f fps @ %.0fx%.0f%@",
            supportName(),
            _cartName,
            @[@"nearest", @"bilinear", @"lanczos3", @"directional"][_renderer.filter],
            kof98_speed(_game), fps, _renderer.drawableSize.width, _renderer.drawableSize.height,
            idle ? @" — board idle (no system ROM): showing cartridge art + audio self-test" : @""];
        [self updateHud:fps];
    }
}

/// The `1` overlay. An AppKit view on top of the Metal layer: crisp text at any scale, nothing to encode on the
/// GPU, and it costs nothing while hidden. Semi-transparent black background, monospaced green text — the same shape
/// as the C host's HUD (`games/kof/third_party/d2r_gfx/gfx/nvn/fps_overlay.c`).
- (void)buildHud {
    NSView *hud = [[NSView alloc] initWithFrame:NSMakeRect(16, 16, 620, 300)];
    hud.wantsLayer = YES;
    hud.layer.backgroundColor = [[NSColor colorWithWhite:0.0 alpha:0.55] CGColor];
    hud.layer.cornerRadius = 10;
    hud.layer.borderWidth = 1;
    hud.layer.borderColor = [[NSColor colorWithWhite:1.0 alpha:0.15] CGColor];

    NSTextField *text = [[NSTextField alloc] initWithFrame:NSMakeRect(14, 10, 592, 280)];
    text.bezeled = NO;
    text.drawsBackground = NO;
    text.editable = NO;
    text.selectable = NO;
    text.usesSingleLineMode = NO;
    text.lineBreakMode = NSLineBreakByClipping;
    text.font = [NSFont monospacedSystemFontOfSize:12 weight:NSFontWeightRegular];
    text.textColor = [NSColor colorWithCalibratedRed:0.35 green:1.0 blue:0.45 alpha:1.0];
    text.stringValue = @"";
    [hud addSubview:text];

    hud.hidden = YES;
    [self.window.contentView addSubview:hud];
    _hud = hud;
    _hudText = text;
    if ([NSProcessInfo.processInfo.environment[@"KOF98_HUD"] boolValue]) {
        hud.hidden = NO;
    }
}

/// Keep the panel anchored to the top-**right** corner of the picture area when the window resizes.
- (void)layoutHud {
    if (!_hud) return;
    NSRect b = self.window.contentView.bounds;
    NSSize size = _hud.frame.size;
    CGFloat x = MAX(16, b.size.width - size.width - 16);
    _hud.frame = NSMakeRect(x, b.size.height - size.height - 16, size.width, size.height);
}

- (void)updateHud:(double)fps {
    if (!_hud || _hud.isHidden) return;
    _hudText.stringValue = [NSString stringWithFormat:
        @"FPS %.0f   %.0fx%.0f   speed %.2fx\n"
         "%s   filter %@   linear light %@\n"
         "frames %llu\n"
         "\n"
         "Hotkeys\n"
         "  1   show / hide this panel\n"
         "\n"
         "Keyboard\n"
         "  W A S D      move (joystick)\n"
         "  U I O P      A B C D  (punch / kick / heavy punch / heavy kick)\n"
         "  8 / 9        A+B+C / A+B+C+D\n"
         "  2             coin\n"
         "  3             start\n"
         "  4             settings (open)\n"
         "  5             settings (close)\n"
         "  =  (keypad +) front-end +  (confirm a mode)\n"
         "  -  (keypad -) front-end -   (Esc does the same)\n"
         "\n"
         "Controller\n"
         "  d-pad / left stick, A B X Y, Menu(+), Options(-), L1 coin, R1 start",
        fps,
        _renderer.drawableSize.width, _renderer.drawableSize.height,
        kof98_speed(_game),
        _cartName.UTF8String,
        @[ @"nearest", @"bilinear", @"lanczos3", @"directional" ][_renderer.filter],
        _renderer.linearLight ? @"on" : @"off",
        (unsigned long long)kof98_frame_count(_game)];
    [_hudText sizeToFit];
    // Keep the panel at least as large as the text, but never wider than the window.
    NSRect b = self.window.contentView.bounds;
    CGFloat w = MIN(MAX(_hud.frame.size.width, _hudText.frame.size.width + 28), b.size.width - 32);
    CGFloat h = MIN(_hudText.frame.size.height + 20, b.size.height - 32);
    // Top-right corner, with the same 16 pt inset as the rest of the window chrome.
    CGFloat x = MAX(16, b.size.width - w - 16);
    _hud.frame = NSMakeRect(x, b.size.height - h - 16, w, h);
    _hudText.frame = NSMakeRect(14, 10, w - 28, h - 20);
}

- (void)windowDidResize:(NSNotification *)note {
    (void)note;
    [_renderer resize:_window.contentView.bounds.size scale:_window.backingScaleFactor];
    [self layoutHud];
}

- (BOOL)acceptsFirstResponder { return YES; }

- (void)keyDown:(NSEvent *)event {
    if (event.isARepeat) {
        return;
    }
    [self keyStateChanged:event.keyCode down:YES];
}

- (void)keyUp:(NSEvent *)event {
    [self keyStateChanged:event.keyCode down:NO];
}

/// One place where a physical key changes state. Called by the responder path (KofMetalView), by the local
/// event monitor, and by `KOF98_KEYTEST` — so a headless check exercises exactly what a player's key does.
- (void)keyStateChanged:(unsigned short)code down:(BOOL)down {
    // `1` toggles the info panel (the same key the C host uses). It is not rebindable, and not a game input.
    if (down && code == kVK_ANSI_1) {
        [_hud setHidden:!_hud.isHidden];
        if (!_hud.isHidden) {
            [self layoutHud];
            [self updateHud:0];
        }
        return;
    }
    // `4` opens the settings window, `5` closes it (the PC default the README documents). They are
    // front-end keys, not game inputs, so they never reach the pad word.
    if (down && code == kVK_ANSI_4) {
        @try {
            [self openSettings:nil];
        } @catch (NSException *e) {
            fprintf(stderr, "kof98-rust: settings window failed: %s: %s\n",
                    e.name.UTF8String, e.reason.UTF8String);
        }
        return;
    }
    if (down && code == kVK_ANSI_5) {
        @try {
            [_settings close:nil];
        } @catch (NSException *e) {
            fprintf(stderr, "kof98-rust: settings close failed: %s: %s\n",
                    e.name.UTF8String, e.reason.UTF8String);
        }
        return;
    }
    if (code < 128) {
        _keys[code] = down;
    }
    if (getenv("KOF98_KEYLOG")) {
        fprintf(stderr, "kof98-rust: key %u %s\n", (unsigned)code, down ? "down" : "up");
    }
}

- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)sender {
    (void)sender;
    return YES;
}

- (void)applicationWillTerminate:(NSNotification *)note {
    (void)note;
    [_audio stop];
    if (_game) {
        kof98_free(_game);
        _game = NULL;
    }
}

@end

int main(int argc, const char **argv) {
    (void)argc;
    (void)argv;
    @autoreleasepool {
        NSApplication *app = NSApplication.sharedApplication;
        app.activationPolicy = NSApplicationActivationPolicyRegular;
        KofApp *delegate = [KofApp new];
        app.delegate = delegate;
        [app run];
        (void)delegate;
    }
    return 0;
}
