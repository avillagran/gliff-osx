#import "macos_bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreFoundation/CoreFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>

#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void set_err(char *buf, size_t cap, const char *msg) {
    if (!buf || cap == 0) {
        return;
    }
    if (!msg) {
        buf[0] = '\0';
        return;
    }
    strncpy(buf, msg, cap - 1);
    buf[cap - 1] = '\0';
}

static void set_err_ns(char *buf, size_t cap, NSString *msg) {
    if (!buf || cap == 0) {
        return;
    }
    set_err(buf, cap, msg ? msg.UTF8String : "unknown macOS error");
}

void gliff_buf_free(GliffBuf buf) {
    if (buf.data) {
        free(buf.data);
    }
}

// ---------------------------------------------------------------------------
// TCC permissions, App Nap guard, native alert
// ---------------------------------------------------------------------------

int32_t gliff_has_screen_capture_access(void) {
    @autoreleasepool {
        return CGPreflightScreenCaptureAccess() ? 1 : 0;
    }
}

int32_t gliff_request_screen_capture_access(void) {
    @autoreleasepool {
        return CGRequestScreenCaptureAccess() ? 1 : 0;
    }
}

int32_t gliff_has_accessibility_access(int32_t prompt) {
    @autoreleasepool {
        if (!prompt) {
            return AXIsProcessTrusted() ? 1 : 0;
        }
        NSDictionary *opts = @{ (__bridge id)kAXTrustedCheckOptionPrompt : @YES };
        return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts) ? 1 : 0;
    }
}

void *gliff_begin_user_activity(void) {
    @autoreleasepool {
        NSActivityOptions opts =
            NSActivityUserInitiatedAllowingIdleSystemSleep | NSActivityLatencyCritical;
        id<NSObject> token = [[NSProcessInfo processInfo]
            beginActivityWithOptions:opts
                              reason:@"Active Gliff remote desktop session"];
        return token ? (void *)CFBridgingRetain(token) : NULL;
    }
}

void gliff_end_user_activity(void *token) {
    if (!token) {
        return;
    }
    @autoreleasepool {
        id<NSObject> obj = CFBridgingRelease(token);
        if (obj) {
            [[NSProcessInfo processInfo] endActivity:obj];
        }
    }
}

int32_t gliff_prompt_yes_no(const char *title, const char *message, uint32_t timeout_secs) {
    @autoreleasepool {
        if (!title || !message) {
            return -1;
        }
        CFStringRef cfTitle = CFStringCreateWithCString(NULL, title, kCFStringEncodingUTF8);
        CFStringRef cfMsg = CFStringCreateWithCString(NULL, message, kCFStringEncodingUTF8);
        if (!cfTitle || !cfMsg) {
            if (cfTitle) CFRelease(cfTitle);
            if (cfMsg) CFRelease(cfMsg);
            return -1;
        }

        // Default button = "Deny" (Enter selects Deny); Alternate button = "Allow".
        CFOptionFlags response = 0;
        NSTimeInterval t0 = [NSDate timeIntervalSinceReferenceDate];
        SInt32 err = CFUserNotificationDisplayAlert(
            (CFTimeInterval)timeout_secs,
            kCFUserNotificationNoteAlertLevel,
            NULL,
            NULL,
            NULL,
            cfTitle,
            cfMsg,
            CFSTR("Deny"),
            CFSTR("Allow"),
            NULL,
            &response
        );
        NSTimeInterval elapsed = [NSDate timeIntervalSinceReferenceDate] - t0;

        CFRelease(cfTitle);
        CFRelease(cfMsg);

        if (err != 0) {
            return -1;
        }
        CFOptionFlags button = response & 0x3;
        if (button == kCFUserNotificationAlternateResponse) {
            return 1; // Approved ("Allow")
        }
        if (button == kCFUserNotificationCancelResponse &&
            timeout_secs > 0 &&
            elapsed + 0.5 >= (NSTimeInterval)timeout_secs) {
            return 2; // TimedOut
        }
        return 0; // Denied
    }
}

// ---------------------------------------------------------------------------
// Display enumeration
// ---------------------------------------------------------------------------

int32_t gliff_list_displays(GliffDisplayInfo *out, uint32_t cap) {
    @autoreleasepool {
        if (!out || cap == 0) {
            return 0;
        }
        uint32_t max_ids = cap > 32 ? 32 : cap;
        CGDirectDisplayID ids[32];
        uint32_t count = 0;
        CGError err = CGGetActiveDisplayList(max_ids, ids, &count);
        if (err != kCGErrorSuccess) {
            return -1;
        }

        uint32_t written = 0;
        for (uint32_t i = 0; i < count && written < cap; i++) {
            CGDirectDisplayID did = ids[i];
            CGRect bounds = CGDisplayBounds(did);
            uint32_t logical_w = (uint32_t)llround(bounds.size.width);
            uint32_t logical_h = (uint32_t)llround(bounds.size.height);
            if (logical_w == 0 || logical_h == 0) {
                continue;
            }

            uint32_t phys_w = logical_w;
            uint32_t phys_h = logical_h;
            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(did);
            if (mode) {
                size_t pw = CGDisplayModeGetPixelWidth(mode);
                size_t ph = CGDisplayModeGetPixelHeight(mode);
                if (pw > 0 && ph > 0) {
                    phys_w = (uint32_t)pw;
                    phys_h = (uint32_t)ph;
                }
                CGDisplayModeRelease(mode);
            }

            float scale = (float)phys_w / (float)logical_w;
            if (scale < 0.5f || scale > 8.0f) {
                scale = 1.0f;
            }

            GliffDisplayInfo info;
            info.display_id = (uint32_t)did;
            info.width = phys_w;
            info.height = phys_h;
            info.logical_width = logical_w;
            info.logical_height = logical_h;
            info.origin_x = (int32_t)llround(bounds.origin.x);
            info.origin_y = (int32_t)llround(bounds.origin.y);
            info.scale = scale;
            info.primary = CGDisplayIsMain(did) ? 1 : 0;
            out[written++] = info;
        }
        return (int32_t)written;
    }
}

// ---------------------------------------------------------------------------
// Metal device & compute pipelines
// ---------------------------------------------------------------------------

typedef struct {
    int32_t width;
    int32_t height;
    int32_t has_aux;
    int32_t _pad;
} SplitParams;

typedef struct {
    int32_t dst_x;
    int32_t dst_y;
    int32_t dst_w;
    int32_t dst_h;
} BlitParams;

@interface GliffMetalState : NSObject
@property (nonatomic, strong) id<MTLDevice> device;
@property (nonatomic, strong) id<MTLCommandQueue> queue;
@property (nonatomic, strong) id<MTLComputePipelineState> splitPipeline;
@property (nonatomic, strong) id<MTLComputePipelineState> blitPipeline;
@property (nonatomic, assign) CVMetalTextureCacheRef texCache;
@end

@implementation GliffMetalState
- (void)dealloc {
    if (_texCache) {
        CFRelease(_texCache);
        _texCache = NULL;
    }
}
@end

void *gliff_metal_create(const char *shader_src, char *err_buf, size_t err_cap) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) {
            set_err(err_buf, err_cap, "no Metal GPU device available");
            return NULL;
        }
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        if (!queue) {
            set_err(err_buf, err_cap, "failed to create Metal command queue");
            return NULL;
        }

        NSError *error = nil;
        NSString *src = [NSString stringWithUTF8String:shader_src ? shader_src : ""];
        id<MTLLibrary> lib = [dev newLibraryWithSource:src options:nil error:&error];
        if (!lib) {
            set_err_ns(err_buf, err_cap, error.localizedDescription ?: @"compile Metal shader failed");
            return NULL;
        }

        id<MTLFunction> splitFn = [lib newFunctionWithName:@"split_avc444"];
        id<MTLFunction> blitFn = [lib newFunctionWithName:@"blit_composite"];
        if (!splitFn || !blitFn) {
            set_err(err_buf, err_cap, "missing Metal kernel functions in split.metal");
            return NULL;
        }

        id<MTLComputePipelineState> splitPipe =
            [dev newComputePipelineStateWithFunction:splitFn error:&error];
        if (!splitPipe) {
            set_err_ns(err_buf, err_cap, error.localizedDescription ?: @"create split pipeline failed");
            return NULL;
        }
        id<MTLComputePipelineState> blitPipe =
            [dev newComputePipelineStateWithFunction:blitFn error:&error];
        if (!blitPipe) {
            set_err_ns(err_buf, err_cap, error.localizedDescription ?: @"create blit pipeline failed");
            return NULL;
        }

        CVMetalTextureCacheRef cache = NULL;
        CVReturn cvr = CVMetalTextureCacheCreate(kCFAllocatorDefault, NULL, dev, NULL, &cache);
        if (cvr != kCVReturnSuccess || !cache) {
            set_err(err_buf, err_cap, "CVMetalTextureCacheCreate failed");
            return NULL;
        }

        GliffMetalState *st = [GliffMetalState new];
        st.device = dev;
        st.queue = queue;
        st.splitPipeline = splitPipe;
        st.blitPipeline = blitPipe;
        st.texCache = cache;
        return (void *)CFBridgingRetain(st);
    }
}

void gliff_metal_destroy(void *dev) {
    if (!dev) return;
    @autoreleasepool {
        CFBridgingRelease(dev);
    }
}

void gliff_metal_adapter_name(void *dev, char *out_buf, size_t out_cap) {
    if (!out_buf || out_cap == 0) return;
    @autoreleasepool {
        if (!dev) {
            set_err(out_buf, out_cap, "unknown");
            return;
        }
        GliffMetalState *st = (__bridge GliffMetalState *)dev;
        set_err_ns(out_buf, out_cap, st.device.name ?: @"Apple Metal GPU");
    }
}

// ---------------------------------------------------------------------------
// CVPixelBuffer helpers & Metal multi-monitor blit
// ---------------------------------------------------------------------------

void gliff_pixel_buffer_retain(void *pb) {
    if (pb) {
        CFRetain((CVPixelBufferRef)pb);
    }
}

void gliff_pixel_buffer_release(void *pb) {
    if (pb) {
        CFRelease((CVPixelBufferRef)pb);
    }
}

int32_t gliff_pixel_buffer_read_bgra(
    void *pb_void,
    uint8_t *dst,
    size_t dst_cap,
    uint32_t *out_w,
    uint32_t *out_h
) {
    if (!pb_void || !dst || !out_w || !out_h) {
        return -1;
    }
    CVPixelBufferRef pb = (CVPixelBufferRef)pb_void;
    size_t w = CVPixelBufferGetWidth(pb);
    size_t h = CVPixelBufferGetHeight(pb);
    size_t row_bytes = w * 4;
    if (w == 0 || h == 0 || row_bytes * h > dst_cap) {
        return -1;
    }

    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return -1;
    }
    const uint8_t *src = (const uint8_t *)CVPixelBufferGetBaseAddress(pb);
    size_t stride = CVPixelBufferGetBytesPerRow(pb);
    if (!src || stride < row_bytes) {
        CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
        return -1;
    }

    for (size_t y = 0; y < h; y++) {
        memcpy(dst + y * row_bytes, src + y * stride, row_bytes);
    }
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    *out_w = (uint32_t)w;
    *out_h = (uint32_t)h;
    return 0;
}

void *gliff_create_bgra_pixel_buffer(uint32_t width, uint32_t height) {
    @autoreleasepool {
        NSDictionary *attrs = @{
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
            (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey : @YES,
        };
        CVPixelBufferRef pb = NULL;
        CVReturn r = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            (__bridge CFDictionaryRef)attrs,
            &pb
        );
        if (r != kCVReturnSuccess || !pb) {
            return NULL;
        }
        // Clear to opaque black once on allocation.
        if (CVPixelBufferLockBaseAddress(pb, 0) == kCVReturnSuccess) {
            uint8_t *base = (uint8_t *)CVPixelBufferGetBaseAddress(pb);
            size_t bpr = CVPixelBufferGetBytesPerRow(pb);
            if (base) {
                memset(base, 0, bpr * height);
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);
        }
        return (void *)pb;
    }
}

int32_t gliff_metal_blit_subrect(
    void *metal_dev,
    void *src_bgra_pb,
    void *dst_bgra_pb,
    int32_t dst_x,
    int32_t dst_y,
    int32_t dst_w,
    int32_t dst_h
) {
    if (!metal_dev || !src_bgra_pb || !dst_bgra_pb || dst_w <= 0 || dst_h <= 0) {
        return -1;
    }
    @autoreleasepool {
        GliffMetalState *st = (__bridge GliffMetalState *)metal_dev;
        CVPixelBufferRef srcPb = (CVPixelBufferRef)src_bgra_pb;
        CVPixelBufferRef dstPb = (CVPixelBufferRef)dst_bgra_pb;

        CVMetalTextureRef srcTexRef = NULL;
        CVMetalTextureRef dstTexRef = NULL;
        CVReturn r1 = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault,
            st.texCache,
            srcPb,
            NULL,
            MTLPixelFormatBGRA8Unorm,
            CVPixelBufferGetWidth(srcPb),
            CVPixelBufferGetHeight(srcPb),
            0,
            &srcTexRef
        );
        CVReturn r2 = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault,
            st.texCache,
            dstPb,
            NULL,
            MTLPixelFormatBGRA8Unorm,
            CVPixelBufferGetWidth(dstPb),
            CVPixelBufferGetHeight(dstPb),
            0,
            &dstTexRef
        );
        if (r1 != kCVReturnSuccess || r2 != kCVReturnSuccess || !srcTexRef || !dstTexRef) {
            if (srcTexRef) CFRelease(srcTexRef);
            if (dstTexRef) CFRelease(dstTexRef);
            return -1;
        }

        id<MTLTexture> srcTex = CVMetalTextureGetTexture(srcTexRef);
        id<MTLTexture> dstTex = CVMetalTextureGetTexture(dstTexRef);

        id<MTLCommandBuffer> cmd = [st.queue commandBuffer];
        id<MTLComputeCommandEncoder> enc = [cmd computeCommandEncoder];
        [enc setComputePipelineState:st.blitPipeline];
        [enc setTexture:srcTex atIndex:0];
        [enc setTexture:dstTex atIndex:1];
        BlitParams params = { dst_x, dst_y, dst_w, dst_h };
        [enc setBytes:&params length:sizeof(params) atIndex:0];

        MTLSize tg = MTLSizeMake(16, 16, 1);
        MTLSize groups = MTLSizeMake(
            ((NSUInteger)dst_w + 15) / 16,
            ((NSUInteger)dst_h + 15) / 16,
            1
        );
        [enc dispatchThreadgroups:groups threadsPerThreadgroup:tg];
        [enc endEncoding];
        [cmd commit];
        [cmd waitUntilCompleted];

        CFRelease(srcTexRef);
        CFRelease(dstTexRef);
        CVMetalTextureCacheFlush(st.texCache, 0);
        return (cmd.status == MTLCommandBufferStatusCompleted) ? 0 : -1;
    }
}

// ---------------------------------------------------------------------------
// ScreenCaptureKit stream
// ---------------------------------------------------------------------------

@interface GliffSCStreamHolder : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, strong) SCStream *stream;
@property (nonatomic, strong) dispatch_queue_t sampleQueue;
@property (nonatomic, assign) GliffFrameCallback onFrame;
@property (nonatomic, assign) GliffStopCallback onStop;
@property (nonatomic, assign) void *ctx;
@property (nonatomic, assign) BOOL stopped;
@end

@implementation GliffSCStreamHolder

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type {
    if (self.stopped || type != SCStreamOutputTypeScreen || !sampleBuffer) {
        return;
    }
    if (!CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        if (dict) {
            NSNumber *statusNum =
                (__bridge NSNumber *)CFDictionaryGetValue(dict, (__bridge const void *)SCStreamFrameInfoStatus);
            if (statusNum && statusNum.integerValue != SCFrameStatusComplete) {
                return;
            }
        }
    }

    CVImageBufferRef imgBuf = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!imgBuf) {
        return;
    }
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(imgBuf);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(imgBuf);
    if (w == 0 || h == 0) {
        return;
    }

    // Retain for Rust ownership; Rust releases via gliff_pixel_buffer_release.
    CFRetain(imgBuf);
    if (self.onFrame) {
        self.onFrame(self.ctx, (void *)imgBuf, w, h);
    } else {
        CFRelease(imgBuf);
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    if (self.stopped) {
        return;
    }
    self.stopped = YES;
    if (self.onStop) {
        const char *msg = error ? error.localizedDescription.UTF8String : NULL;
        self.onStop(self.ctx, msg);
    }
}

@end

void *gliff_sc_stream_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t max_fps,
    GliffFrameCallback on_frame,
    GliffStopCallback on_stop,
    void *ctx,
    char *err_buf,
    size_t err_cap
) {
    @autoreleasepool {
        if (!CGPreflightScreenCaptureAccess()) {
            set_err(
                err_buf,
                err_cap,
                "macOS Screen Recording permission denied (enable GliffOSX in System Settings -> Privacy & Security -> Screen & System Audio Recording)"
            );
            return NULL;
        }

        __block SCShareableContent *shareable = nil;
        __block NSError *contentErr = nil;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);

        [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                   onScreenWindowsOnly:YES
                                                     completionHandler:^(SCShareableContent *content, NSError *error) {
            shareable = content;
            contentErr = error;
            dispatch_semaphore_signal(sem);
        }];

        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {
            set_err(err_buf, err_cap, "timed out waiting for ScreenCaptureKit shareable content");
            return NULL;
        }
        if (!shareable) {
            set_err_ns(err_buf, err_cap, contentErr.localizedDescription ?: @"SCShareableContent failed");
            return NULL;
        }

        SCDisplay *target = nil;
        for (SCDisplay *d in shareable.displays) {
            if (d.displayID == display_id) {
                target = d;
                break;
            }
        }
        if (!target) {
            set_err(err_buf, err_cap, "target display not found in ScreenCaptureKit");
            return NULL;
        }

        SCContentFilter *filter =
            [[SCContentFilter alloc] initWithDisplay:target excludingWindows:@[]];
        SCStreamConfiguration *cfg = [SCStreamConfiguration new];
        cfg.width = width;
        cfg.height = height;
        cfg.pixelFormat = kCVPixelFormatType_32BGRA;
        cfg.showsCursor = NO;
        // capturesAudio defaults to NO on macOS 13+ and we never attach an audio output.
        cfg.queueDepth = 3;
        cfg.colorSpaceName = kCGColorSpaceSRGB;
        cfg.minimumFrameInterval = CMTimeMake(1, max_fps > 0 ? (int32_t)max_fps : 60);

        GliffSCStreamHolder *holder = [GliffSCStreamHolder new];
        holder.onFrame = on_frame;
        holder.onStop = on_stop;
        holder.ctx = ctx;
        holder.stopped = NO;
        holder.sampleQueue = dispatch_queue_create("com.avillagran.gliff-osx.sc", DISPATCH_QUEUE_SERIAL);

        SCStream *stream = [[SCStream alloc] initWithFilter:filter
                                              configuration:cfg
                                                   delegate:holder];
        holder.stream = stream;

        NSError *addErr = nil;
        if (![stream addStreamOutput:holder
                                type:SCStreamOutputTypeScreen
                  sampleHandlerQueue:holder.sampleQueue
                               error:&addErr]) {
            set_err_ns(err_buf, err_cap, addErr.localizedDescription ?: @"SCStream addStreamOutput failed");
            return NULL;
        }

        __block NSError *startErr = nil;
        dispatch_semaphore_t startSem = dispatch_semaphore_create(0);
        [stream startCaptureWithCompletionHandler:^(NSError *error) {
            startErr = error;
            dispatch_semaphore_signal(startSem);
        }];
        if (dispatch_semaphore_wait(startSem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) {
            set_err(err_buf, err_cap, "timed out starting ScreenCaptureKit stream");
            return NULL;
        }
        if (startErr) {
            set_err_ns(err_buf, err_cap, startErr.localizedDescription ?: @"SCStream startCapture failed");
            return NULL;
        }

        return (void *)CFBridgingRetain(holder);
    }
}

void gliff_sc_stream_stop(void *stream_void) {
    if (!stream_void) return;
    @autoreleasepool {
        GliffSCStreamHolder *holder = CFBridgingRelease(stream_void);
        holder.stopped = YES;
        holder.onFrame = NULL;
        holder.onStop = NULL;
        if (holder.stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [holder.stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
            holder.stream = nil;
        }
    }
}

// ---------------------------------------------------------------------------
// VideoToolbox + Metal 4:4:4 hardware H.264 encoder
// ---------------------------------------------------------------------------

typedef struct {
    NSMutableData *annexb;
    BOOL is_keyframe;
    OSStatus status;
    BOOL received;
} VtOutputSlot;

static const uint8_t ANNEXB_START_CODE[4] = { 0, 0, 0, 1 };

static void vt_output_callback(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    VtOutputSlot *slot = (VtOutputSlot *)outputCallbackRefCon;
    if (!slot) {
        return;
    }
    slot->status = status;
    slot->received = YES;
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) {
        return;
    }

    // Determine whether this sample is a keyframe (IDR).
    BOOL is_key = YES;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        if (dict && CFDictionaryContainsKey(dict, kCMSampleAttachmentKey_NotSync)) {
            CFBooleanRef notSync =
                (CFBooleanRef)CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync);
            if (notSync == kCFBooleanTrue) {
                is_key = NO;
            }
        }
    }
    slot->is_keyframe = is_key;

    NSMutableData *out = [NSMutableData dataWithCapacity:65536];
    int nal_len_bytes = 4;

    CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
    if (fmt) {
        size_t param_count = 0;
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            fmt, 0, NULL, NULL, &param_count, &nal_len_bytes
        );
        if (nal_len_bytes != 1 && nal_len_bytes != 2 && nal_len_bytes != 4) {
            nal_len_bytes = 4;
        }
        if (is_key) {
            for (size_t i = 0; i < param_count; i++) {
                const uint8_t *ps = NULL;
                size_t ps_size = 0;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, i, &ps, &ps_size, NULL, NULL) == noErr &&
                    ps && ps_size > 0) {
                    [out appendBytes:ANNEXB_START_CODE length:4];
                    [out appendBytes:ps length:ps_size];
                }
            }
        }
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
    if (block) {
        size_t total_len = CMBlockBufferGetDataLength(block);
        if (total_len > 0) {
            NSMutableData *tmpCopy = nil;
            const uint8_t *ptr = NULL;
            size_t len_at_offset = 0;
            if (CMBlockBufferGetDataPointer(block, 0, &len_at_offset, NULL, (char **)&ptr) != noErr ||
                len_at_offset < total_len) {
                tmpCopy = [NSMutableData dataWithLength:total_len];
                if (CMBlockBufferCopyDataBytes(block, 0, total_len, tmpCopy.mutableBytes) == noErr) {
                    ptr = (const uint8_t *)tmpCopy.bytes;
                } else {
                    ptr = NULL;
                }
            }
            if (ptr) {
                size_t pos = 0;
                while (pos + (size_t)nal_len_bytes <= total_len) {
                    uint32_t nalu_len = 0;
                    for (int b = 0; b < nal_len_bytes; b++) {
                        nalu_len = (nalu_len << 8) | ptr[pos + (size_t)b];
                    }
                    pos += (size_t)nal_len_bytes;
                    if (nalu_len == 0 || pos + nalu_len > total_len) {
                        break;
                    }
                    [out appendBytes:ANNEXB_START_CODE length:4];
                    [out appendBytes:(ptr + pos) length:nalu_len];
                    pos += nalu_len;
                }
            }
        }
    }

    slot->annexb = out;
}

static OSStatus configure_vt_session(
    VTCompressionSessionRef session,
    uint32_t bitrate,
    uint32_t framerate
) {
    VTSessionSetProperty(session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_H264EntropyMode, kVTH264EntropyMode_CABAC);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2);

    uint32_t fps = framerate > 0 ? framerate : 60;
    uint32_t bps = bitrate > 100000 ? bitrate : 100000;
    NSNumber *bpsNum = @(bps);
    NSNumber *fpsNum = @(fps);
    NSNumber *gopNum = @(fps * 10);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFTypeRef)bpsNum);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFTypeRef)fpsNum);
    VTSessionSetProperty(session, kVTCompressionPropertyKey_MaxKeyFrameInterval, (__bridge CFTypeRef)gopNum);
    // Soft peak cap (2x average over 1s) to prevent single-frame spikes without hurting quality.
    NSArray *limits = @[ @(bps / 4), @(1.0) ];
    VTSessionSetProperty(session, kVTCompressionPropertyKey_DataRateLimits, (__bridge CFTypeRef)limits);
    return VTCompressionSessionPrepareToEncodeFrames(session);
}

static CVPixelBufferPoolRef create_nv12_pool(uint32_t width, uint32_t height) {
    NSDictionary *poolAttrs = @{
        (__bridge NSString *)kCVPixelBufferPoolMinimumBufferCountKey : @3,
    };
    NSDictionary *pbAttrs = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
        (__bridge NSString *)kCVPixelBufferWidthKey : @(width),
        (__bridge NSString *)kCVPixelBufferHeightKey : @(height),
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
        (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey : @YES,
    };
    CVPixelBufferPoolRef pool = NULL;
    CVReturn r = CVPixelBufferPoolCreate(
        kCFAllocatorDefault,
        (__bridge CFDictionaryRef)poolAttrs,
        (__bridge CFDictionaryRef)pbAttrs,
        &pool
    );
    return (r == kCVReturnSuccess) ? pool : NULL;
}

int32_t gliff_vt_probe(char *name_buf, size_t name_cap, char *err_buf, size_t err_cap) {
    @autoreleasepool {
        NSDictionary *spec = @{
            (__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder : @YES,
            (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES,
        };
        VTCompressionSessionRef sess = NULL;
        OSStatus st = VTCompressionSessionCreate(
            kCFAllocatorDefault,
            320,
            240,
            kCMVideoCodecType_H264,
            (__bridge CFDictionaryRef)spec,
            NULL,
            NULL,
            NULL,
            NULL,
            &sess
        );
        if (st != noErr || !sess) {
            set_err(err_buf, err_cap, "no VideoToolbox hardware H.264 encoder available");
            return -1;
        }
        CFBooleanRef usingHw = NULL;
        VTSessionCopyProperty(
            sess,
            kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
            kCFAllocatorDefault,
            &usingHw
        );
        BOOL ok = (usingHw == kCFBooleanTrue);
        if (usingHw) CFRelease(usingHw);
        VTCompressionSessionInvalidate(sess);
        CFRelease(sess);
        if (!ok) {
            set_err(err_buf, err_cap, "VideoToolbox declined hardware H.264 acceleration");
            return -1;
        }
        set_err(name_buf, name_cap, "Apple VideoToolbox Hardware H.264");
        return 0;
    }
}

@interface GliffVtEncoderState : NSObject
@property (nonatomic, strong) GliffMetalState *metal;
@property (nonatomic, assign) uint32_t width;
@property (nonatomic, assign) uint32_t height;
@property (nonatomic, assign) BOOL dual;
@property (nonatomic, assign) int64_t frameIndex;
@property (nonatomic, assign) VTCompressionSessionRef mainSession;
@property (nonatomic, assign) VTCompressionSessionRef auxSession;
@property (nonatomic, assign) CVPixelBufferPoolRef mainPool;
@property (nonatomic, assign) CVPixelBufferPoolRef auxPool;
@end

@implementation GliffVtEncoderState {
@public
    VtOutputSlot _mainSlot;
    VtOutputSlot _auxSlot;
}

- (void)dealloc {
    if (_mainSession) {
        VTCompressionSessionInvalidate(_mainSession);
        CFRelease(_mainSession);
        _mainSession = NULL;
    }
    if (_auxSession) {
        VTCompressionSessionInvalidate(_auxSession);
        CFRelease(_auxSession);
        _auxSession = NULL;
    }
    if (_mainPool) {
        CVPixelBufferPoolRelease(_mainPool);
        _mainPool = NULL;
    }
    if (_auxPool) {
        CVPixelBufferPoolRelease(_auxPool);
        _auxPool = NULL;
    }
}
@end

void *gliff_vt_encoder_create(
    void *metal_dev,
    uint32_t width,
    uint32_t height,
    uint32_t bitrate,
    uint32_t framerate,
    int32_t dual,
    char *err_buf,
    size_t err_cap
) {
    @autoreleasepool {
        if (!metal_dev || width < 2 || height < 2) {
            set_err(err_buf, err_cap, "invalid VideoToolbox encoder parameters");
            return NULL;
        }
        GliffMetalState *metal = (__bridge GliffMetalState *)metal_dev;
        GliffVtEncoderState *enc = [GliffVtEncoderState new];
        enc.metal = metal;
        enc.width = width;
        enc.height = height;
        enc.dual = (dual != 0);
        enc.frameIndex = 0;

        NSDictionary *spec = @{
            (__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder : @YES,
            (__bridge NSString *)kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder : @YES,
        };
        NSDictionary *srcAttrs = @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (__bridge NSString *)kCVPixelBufferWidthKey : @(width),
            (__bridge NSString *)kCVPixelBufferHeightKey : @(height),
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{},
        };

        VTCompressionSessionRef mainSess = NULL;
        OSStatus st = VTCompressionSessionCreate(
            kCFAllocatorDefault,
            (int32_t)width,
            (int32_t)height,
            kCMVideoCodecType_H264,
            (__bridge CFDictionaryRef)spec,
            (__bridge CFDictionaryRef)srcAttrs,
            NULL,
            vt_output_callback,
            &enc->_mainSlot,
            &mainSess
        );
        if (st != noErr || !mainSess) {
            set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"VTCompressionSessionCreate(main) failed (%d)", (int)st]);
            return NULL;
        }
        enc.mainSession = mainSess;
        st = configure_vt_session(mainSess, bitrate, framerate);
        if (st != noErr) {
            set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"configure main VT session failed (%d)", (int)st]);
            return NULL;
        }

        enc.mainPool = create_nv12_pool(width, height);
        if (!enc.mainPool) {
            set_err(err_buf, err_cap, "create main NV12 CVPixelBufferPool failed");
            return NULL;
        }

        if (enc.dual) {
            VTCompressionSessionRef auxSess = NULL;
            st = VTCompressionSessionCreate(
                kCFAllocatorDefault,
                (int32_t)width,
                (int32_t)height,
                kCMVideoCodecType_H264,
                (__bridge CFDictionaryRef)spec,
                (__bridge CFDictionaryRef)srcAttrs,
                NULL,
                vt_output_callback,
                &enc->_auxSlot,
                &auxSess
            );
            if (st != noErr || !auxSess) {
                set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"VTCompressionSessionCreate(aux) failed (%d)", (int)st]);
                return NULL;
            }
            enc.auxSession = auxSess;
            st = configure_vt_session(auxSess, bitrate, framerate);
            if (st != noErr) {
                set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"configure aux VT session failed (%d)", (int)st]);
                return NULL;
            }
            enc.auxPool = create_nv12_pool(width, height);
            if (!enc.auxPool) {
                set_err(err_buf, err_cap, "create aux NV12 CVPixelBufferPool failed");
                return NULL;
            }
        }

        return (void *)CFBridgingRetain(enc);
    }
}

void gliff_vt_encoder_destroy(void *enc) {
    if (!enc) return;
    @autoreleasepool {
        CFBridgingRelease(enc);
    }
}

void gliff_vt_encoder_set_rate(void *enc_void, uint32_t bitrate, uint32_t framerate) {
    if (!enc_void) return;
    @autoreleasepool {
        GliffVtEncoderState *enc = (__bridge GliffVtEncoderState *)enc_void;
        uint32_t fps = framerate > 0 ? framerate : 60;
        uint32_t bps = bitrate > 100000 ? bitrate : 100000;
        NSNumber *bpsNum = @(bps);
        NSNumber *fpsNum = @(fps);
        NSArray *limits = @[ @(bps / 4), @(1.0) ];
        if (enc.mainSession) {
            VTSessionSetProperty(enc.mainSession, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFTypeRef)bpsNum);
            VTSessionSetProperty(enc.mainSession, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFTypeRef)fpsNum);
            VTSessionSetProperty(enc.mainSession, kVTCompressionPropertyKey_DataRateLimits, (__bridge CFTypeRef)limits);
        }
        if (enc.auxSession) {
            VTSessionSetProperty(enc.auxSession, kVTCompressionPropertyKey_AverageBitRate, (__bridge CFTypeRef)bpsNum);
            VTSessionSetProperty(enc.auxSession, kVTCompressionPropertyKey_ExpectedFrameRate, (__bridge CFTypeRef)fpsNum);
            VTSessionSetProperty(enc.auxSession, kVTCompressionPropertyKey_DataRateLimits, (__bridge CFTypeRef)limits);
        }
    }
}

static GliffBuf copy_nsdata_to_buf(NSData *data) {
    GliffBuf b = { NULL, 0 };
    if (!data || data.length == 0) {
        return b;
    }
    uint8_t *mem = (uint8_t *)malloc(data.length);
    if (!mem) {
        return b;
    }
    memcpy(mem, data.bytes, data.length);
    b.data = mem;
    b.len = data.length;
    return b;
}

int32_t gliff_vt_encoder_encode(
    void *enc_void,
    void *src_bgra_pb,
    int32_t force_keyframe,
    GliffBuf *out_main,
    GliffBuf *out_aux,
    int32_t *out_is_keyframe,
    char *err_buf,
    size_t err_cap
) {
    if (!enc_void || !src_bgra_pb || !out_main || !out_aux || !out_is_keyframe) {
        set_err(err_buf, err_cap, "null argument to gliff_vt_encoder_encode");
        return -1;
    }
    out_main->data = NULL;
    out_main->len = 0;
    out_aux->data = NULL;
    out_aux->len = 0;
    *out_is_keyframe = 0;

    @autoreleasepool {
        GliffVtEncoderState *enc = (__bridge GliffVtEncoderState *)enc_void;
        GliffMetalState *metal = enc.metal;
        CVPixelBufferRef srcPb = (CVPixelBufferRef)src_bgra_pb;

        CVPixelBufferRef mainPb = NULL;
        CVPixelBufferRef auxPb = NULL;
        if (CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, enc.mainPool, &mainPb) != kCVReturnSuccess || !mainPb) {
            set_err(err_buf, err_cap, "failed to allocate main NV12 surface from pool");
            return -1;
        }
        if (enc.dual) {
            if (CVPixelBufferPoolCreatePixelBuffer(kCFAllocatorDefault, enc.auxPool, &auxPb) != kCVReturnSuccess || !auxPb) {
                CFRelease(mainPb);
                set_err(err_buf, err_cap, "failed to allocate aux NV12 surface from pool");
                return -1;
            }
        }

        // Wrap BGRA input and NV12 output planes as zero-copy Metal textures.
        CVMetalTextureRef srcTexRef = NULL;
        CVMetalTextureRef mainYRef = NULL;
        CVMetalTextureRef mainUVRef = NULL;
        CVMetalTextureRef auxYRef = NULL;
        CVMetalTextureRef auxUVRef = NULL;

        CVReturn r = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, metal.texCache, srcPb, NULL,
            MTLPixelFormatBGRA8Unorm,
            CVPixelBufferGetWidth(srcPb), CVPixelBufferGetHeight(srcPb),
            0, &srcTexRef
        );
        if (r == kCVReturnSuccess) {
            r = CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, metal.texCache, mainPb, NULL,
                MTLPixelFormatR8Unorm, enc.width, enc.height, 0, &mainYRef
            );
        }
        if (r == kCVReturnSuccess) {
            r = CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, metal.texCache, mainPb, NULL,
                MTLPixelFormatRG8Unorm, enc.width / 2, enc.height / 2, 1, &mainUVRef
            );
        }
        if (r == kCVReturnSuccess && enc.dual) {
            r = CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, metal.texCache, auxPb, NULL,
                MTLPixelFormatR8Unorm, enc.width, enc.height, 0, &auxYRef
            );
            if (r == kCVReturnSuccess) {
                r = CVMetalTextureCacheCreateTextureFromImage(
                    kCFAllocatorDefault, metal.texCache, auxPb, NULL,
                    MTLPixelFormatRG8Unorm, enc.width / 2, enc.height / 2, 1, &auxUVRef
                );
            }
        }

        if (r != kCVReturnSuccess || !srcTexRef || !mainYRef || !mainUVRef ||
            (enc.dual && (!auxYRef || !auxUVRef))) {
            if (srcTexRef) CFRelease(srcTexRef);
            if (mainYRef) CFRelease(mainYRef);
            if (mainUVRef) CFRelease(mainUVRef);
            if (auxYRef) CFRelease(auxYRef);
            if (auxUVRef) CFRelease(auxUVRef);
            CFRelease(mainPb);
            if (auxPb) CFRelease(auxPb);
            set_err(err_buf, err_cap, "CVMetalTextureCacheCreateTextureFromImage failed");
            return -1;
        }

        id<MTLTexture> srcTex = CVMetalTextureGetTexture(srcTexRef);
        id<MTLTexture> mainY = CVMetalTextureGetTexture(mainYRef);
        id<MTLTexture> mainUV = CVMetalTextureGetTexture(mainUVRef);
        id<MTLTexture> auxY = enc.dual ? CVMetalTextureGetTexture(auxYRef) : mainY;
        id<MTLTexture> auxUV = enc.dual ? CVMetalTextureGetTexture(auxUVRef) : mainUV;

        id<MTLCommandBuffer> cmd = [metal.queue commandBuffer];
        id<MTLComputeCommandEncoder> ce = [cmd computeCommandEncoder];
        [ce setComputePipelineState:metal.splitPipeline];
        [ce setTexture:srcTex atIndex:0];
        [ce setTexture:mainY atIndex:1];
        [ce setTexture:mainUV atIndex:2];
        [ce setTexture:auxY atIndex:3];
        [ce setTexture:auxUV atIndex:4];
        SplitParams params = { (int32_t)enc.width, (int32_t)enc.height, enc.dual ? 1 : 0, 0 };
        [ce setBytes:&params length:sizeof(params) atIndex:0];

        MTLSize tg = MTLSizeMake(16, 16, 1);
        MTLSize groups = MTLSizeMake(
            ((NSUInteger)(enc.width / 2) + 15) / 16,
            ((NSUInteger)(enc.height / 2) + 15) / 16,
            1
        );
        [ce dispatchThreadgroups:groups threadsPerThreadgroup:tg];
        [ce endEncoding];
        [cmd commit];
        [cmd waitUntilCompleted];

        CFRelease(srcTexRef);
        CFRelease(mainYRef);
        CFRelease(mainUVRef);
        if (auxYRef) CFRelease(auxYRef);
        if (auxUVRef) CFRelease(auxUVRef);
        CVMetalTextureCacheFlush(metal.texCache, 0);

        if (cmd.status != MTLCommandBufferStatusCompleted) {
            CFRelease(mainPb);
            if (auxPb) CFRelease(auxPb);
            set_err(err_buf, err_cap, "Metal split_avc444 compute command failed");
            return -1;
        }

        // Submit main (and aux if 4:4:4) to VideoToolbox hardware encoders.
        CMTime pts = CMTimeMake(enc.frameIndex++, 60);
        CMTime dur = CMTimeMake(1, 60);
        NSDictionary *frameProps = force_keyframe
            ? @{ (__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame : @YES }
            : nil;

        enc->_mainSlot.annexb = nil;
        enc->_mainSlot.is_keyframe = NO;
        enc->_mainSlot.status = noErr;
        enc->_mainSlot.received = NO;

        enc->_auxSlot.annexb = nil;
        enc->_auxSlot.is_keyframe = NO;
        enc->_auxSlot.status = noErr;
        enc->_auxSlot.received = NO;

        OSStatus st1 = VTCompressionSessionEncodeFrame(
            enc.mainSession,
            mainPb,
            pts,
            dur,
            (__bridge CFDictionaryRef)frameProps,
            NULL,
            NULL
        );
        OSStatus st2 = noErr;
        if (st1 == noErr && enc.dual) {
            st2 = VTCompressionSessionEncodeFrame(
                enc.auxSession,
                auxPb,
                pts,
                dur,
                (__bridge CFDictionaryRef)frameProps,
                NULL,
                NULL
            );
        }

        if (st1 == noErr) {
            st1 = VTCompressionSessionCompleteFrames(enc.mainSession, kCMTimeInvalid);
        }
        if (st1 == noErr && st2 == noErr && enc.dual) {
            st2 = VTCompressionSessionCompleteFrames(enc.auxSession, kCMTimeInvalid);
        }

        CFRelease(mainPb);
        if (auxPb) CFRelease(auxPb);

        if (st1 != noErr || !enc->_mainSlot.received || enc->_mainSlot.status != noErr || !enc->_mainSlot.annexb) {
            set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"VideoToolbox main encode failed (%d / %d)", (int)st1, (int)enc->_mainSlot.status]);
            return -1;
        }
        if (enc.dual && (st2 != noErr || !enc->_auxSlot.received || enc->_auxSlot.status != noErr || !enc->_auxSlot.annexb)) {
            set_err_ns(err_buf, err_cap, [NSString stringWithFormat:@"VideoToolbox aux encode failed (%d / %d)", (int)st2, (int)enc->_auxSlot.status]);
            return -1;
        }

        *out_main = copy_nsdata_to_buf(enc->_mainSlot.annexb);
        enc->_mainSlot.annexb = nil;
        if (enc.dual) {
            *out_aux = copy_nsdata_to_buf(enc->_auxSlot.annexb);
            enc->_auxSlot.annexb = nil;
        }
        *out_is_keyframe = enc->_mainSlot.is_keyframe ? 1 : 0;
        return 0;
    }
}

// ---------------------------------------------------------------------------
// CoreGraphics input & hardware cursor
// ---------------------------------------------------------------------------

static CGEventSourceRef shared_event_source(void) {
    static CGEventSourceRef src = NULL;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        src = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    });
    return src;
}

void gliff_input_key(uint16_t keycode, int32_t pressed, uint64_t cg_flags) {
    @autoreleasepool {
        CGEventRef ev = CGEventCreateKeyboardEvent(shared_event_source(), (CGKeyCode)keycode, pressed != 0);
        if (!ev) return;
        CGEventSetFlags(ev, (CGEventFlags)cg_flags);
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev);
    }
}

void gliff_input_mouse_move(double x, double y, uint8_t held_buttons_mask) {
    @autoreleasepool {
        CGPoint pt = CGPointMake(x, y);
        CGEventType evType = kCGEventMouseMoved;
        CGMouseButton btn = kCGMouseButtonLeft;
        if (held_buttons_mask & 0x01) {
            evType = kCGEventLeftMouseDragged;
            btn = kCGMouseButtonLeft;
        } else if (held_buttons_mask & 0x02) {
            evType = kCGEventRightMouseDragged;
            btn = kCGMouseButtonRight;
        } else if (held_buttons_mask & 0x1C) {
            evType = kCGEventOtherMouseDragged;
            btn = kCGMouseButtonCenter;
        }
        CGEventRef ev = CGEventCreateMouseEvent(shared_event_source(), evType, pt, btn);
        if (!ev) return;
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev);
    }
}

void gliff_input_mouse_button(
    double x,
    double y,
    uint8_t button_id,
    int32_t pressed,
    int32_t click_count
) {
    @autoreleasepool {
        CGPoint pt = CGPointMake(x, y);
        CGEventType evType;
        CGMouseButton btn;
        switch (button_id) {
            case 0: // Left
                evType = pressed ? kCGEventLeftMouseDown : kCGEventLeftMouseUp;
                btn = kCGMouseButtonLeft;
                break;
            case 1: // Right
                evType = pressed ? kCGEventRightMouseDown : kCGEventRightMouseUp;
                btn = kCGMouseButtonRight;
                break;
            default: // Middle (2), X1 (3), X2 (4)
                evType = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
                btn = (CGMouseButton)button_id;
                break;
        }
        CGEventRef ev = CGEventCreateMouseEvent(shared_event_source(), evType, pt, btn);
        if (!ev) return;
        if (click_count > 1) {
            CGEventSetIntegerValueField(ev, kCGMouseEventClickState, click_count);
        }
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev);
    }
}

void gliff_input_scroll(int32_t dy, int32_t dx, int32_t is_pixel) {
    @autoreleasepool {
        CGScrollEventUnit unit = is_pixel ? kCGScrollEventUnitPixel : kCGScrollEventUnitLine;
        CGEventRef ev = CGEventCreateScrollWheelEvent2(shared_event_source(), unit, 2, dy, dx, 0);
        if (!ev) return;
        CGEventPost(kCGHIDEventTap, ev);
        CFRelease(ev);
    }
}

int32_t gliff_cursor_pos(double *out_x, double *out_y) {
    if (!out_x || !out_y) return 0;
    @autoreleasepool {
        CGEventRef ev = CGEventCreate(NULL);
        if (!ev) return 0;
        CGPoint pt = CGEventGetLocation(ev);
        CFRelease(ev);
        *out_x = pt.x;
        *out_y = pt.y;
        return 1;
    }
}

int32_t gliff_cursor_shape(
    uint32_t *out_w,
    uint32_t *out_h,
    int32_t *out_hot_x,
    int32_t *out_hot_y,
    GliffBuf *out_argb
) {
    if (!out_w || !out_h || !out_hot_x || !out_hot_y || !out_argb) return 0;
    out_argb->data = NULL;
    out_argb->len = 0;

    @autoreleasepool {
        @try {
            NSCursor *cursor = [NSCursor currentSystemCursor];
            if (!cursor) {
                cursor = [NSCursor arrowCursor];
            }
            NSImage *img = cursor.image;
            if (!img) {
                return 0;
            }
            NSSize ptSize = img.size;
            if (ptSize.width <= 0 || ptSize.height <= 0) {
                return 0;
            }
            uint32_t w = (uint32_t)llround(ptSize.width);
            uint32_t h = (uint32_t)llround(ptSize.height);
            if (w == 0 || h == 0 || w > 256 || h > 256) {
                return 0;
            }

            size_t total = (size_t)w * (size_t)h * 4;
            uint8_t *buf = (uint8_t *)calloc(1, total);
            if (!buf) {
                return 0;
            }

            CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
            CGBitmapInfo info = kCGBitmapByteOrder32Little | kCGImageAlphaPremultipliedFirst;
            CGContextRef ctx = CGBitmapContextCreate(buf, w, h, 8, (size_t)w * 4, cs, info);
            CGColorSpaceRelease(cs);
            if (!ctx) {
                free(buf);
                return 0;
            }

            CGRect rect = CGRectMake(0, 0, w, h);
            CGImageRef cgImg = [img CGImageForProposedRect:&rect context:nil hints:nil];
            if (!cgImg) {
                CGContextRelease(ctx);
                free(buf);
                return 0;
            }
            CGContextDrawImage(ctx, rect, cgImg);
            CGContextRelease(ctx);

            // Convert premultiplied BGRA -> straight BGRA (matching Gliff protocol).
            for (size_t i = 0; i < total; i += 4) {
                uint8_t a = buf[i + 3];
                if (a > 0 && a < 255) {
                    buf[i + 0] = (uint8_t)MIN(255, ((uint32_t)buf[i + 0] * 255) / a);
                    buf[i + 1] = (uint8_t)MIN(255, ((uint32_t)buf[i + 1] * 255) / a);
                    buf[i + 2] = (uint8_t)MIN(255, ((uint32_t)buf[i + 2] * 255) / a);
                }
            }

            NSPoint hot = cursor.hotSpot;
            *out_w = w;
            *out_h = h;
            *out_hot_x = (int32_t)llround(hot.x);
            *out_hot_y = (int32_t)llround(hot.y);
            out_argb->data = buf;
            out_argb->len = total;
            return 1;
        } @catch (NSException *ex) {
            (void)ex;
            return 0;
        }
    }
}

// ---------------------------------------------------------------------------
// NSPasteboard clipboard
// ---------------------------------------------------------------------------

static NSPasteboardType const kGliffOwnSourceType = @"com.avillagran.gliff-osx.own-source";

static void mark_pasteboard_own_source(NSPasteboard *pb) {
    static const uint8_t marker = 1;
    NSData *data = [NSData dataWithBytes:&marker length:1];
    [pb addTypes:@[ kGliffOwnSourceType ] owner:nil];
    [pb setData:data forType:kGliffOwnSourceType];
}

int64_t gliff_pb_change_count(void) {
    @autoreleasepool {
        return (int64_t)[NSPasteboard generalPasteboard].changeCount;
    }
}

int32_t gliff_pb_is_own_source(void) {
    @autoreleasepool {
        NSArray<NSPasteboardType> *types = [NSPasteboard generalPasteboard].types;
        if (!types) return 0;
        return [types containsObject:kGliffOwnSourceType] ? 1 : 0;
    }
}

void gliff_pb_probe(int32_t *has_text, int32_t *has_png, GliffBuf *out_files_nul) {
    if (has_text) *has_text = 0;
    if (has_png) *has_png = 0;
    if (out_files_nul) {
        out_files_nul->data = NULL;
        out_files_nul->len = 0;
    }
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSArray<NSPasteboardType> *types = pb.types;
        if (!types || [types containsObject:kGliffOwnSourceType]) return;

        if (has_text && [types containsObject:NSPasteboardTypeString]) {
            *has_text = 1;
        }
        if (has_png && ([types containsObject:NSPasteboardTypePNG] ||
                        [types containsObject:NSPasteboardTypeTIFF])) {
            *has_png = 1;
        }
        if (out_files_nul && [types containsObject:NSPasteboardTypeFileURL]) {
            NSDictionary *opts = @{ NSPasteboardURLReadingFileURLsOnlyKey : @YES };
            NSArray<NSURL *> *urls = [pb readObjectsForClasses:@[ [NSURL class] ] options:opts];
            if (urls.count > 0) {
                NSMutableData *nulList = [NSMutableData data];
                for (NSURL *u in urls) {
                    if (u.isFileURL && u.path.length > 0) {
                        const char *p = u.path.UTF8String;
                        if (p) {
                            [nulList appendBytes:p length:strlen(p) + 1];
                        }
                    }
                }
                if (nulList.length > 0) {
                    *out_files_nul = copy_nsdata_to_buf(nulList);
                }
            }
        }
    }
}

int32_t gliff_pb_read_text(GliffBuf *out_text) {
    if (!out_text) return 0;
    out_text->data = NULL;
    out_text->len = 0;
    @autoreleasepool {
        NSString *s = [[NSPasteboard generalPasteboard] stringForType:NSPasteboardTypeString];
        if (!s) return 0;
        NSData *data = [s dataUsingEncoding:NSUTF8StringEncoding];
        if (!data) return 0;
        *out_text = copy_nsdata_to_buf(data);
        return out_text->data ? 1 : 0;
    }
}

int32_t gliff_pb_read_png(GliffBuf *out_png) {
    if (!out_png) return 0;
    out_png->data = NULL;
    out_png->len = 0;
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSData *png = [pb dataForType:NSPasteboardTypePNG];
        if (!png) {
            NSData *tiff = [pb dataForType:NSPasteboardTypeTIFF];
            if (tiff) {
                NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:tiff];
                if (rep) {
                    png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                }
            }
        }
        if (!png || png.length == 0) return 0;
        *out_png = copy_nsdata_to_buf(png);
        return out_png->data ? 1 : 0;
    }
}

int64_t gliff_pb_write_text(const uint8_t *data, size_t len, int32_t mark_own_source) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSString *s = [[NSString alloc] initWithBytes:data length:len encoding:NSUTF8StringEncoding];
        if (!s) return (int64_t)pb.changeCount;
        [pb clearContents];
        [pb setString:s forType:NSPasteboardTypeString];
        if (mark_own_source) {
            mark_pasteboard_own_source(pb);
        }
        return (int64_t)pb.changeCount;
    }
}

int64_t gliff_pb_write_png(const uint8_t *data, size_t len, int32_t mark_own_source) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSData *d = [NSData dataWithBytes:data length:len];
        if (!d) return (int64_t)pb.changeCount;
        [pb clearContents];
        [pb setData:d forType:NSPasteboardTypePNG];
        if (mark_own_source) {
            mark_pasteboard_own_source(pb);
        }
        return (int64_t)pb.changeCount;
    }
}

int64_t gliff_pb_write_files(const char *const *paths, size_t count, int32_t mark_own_source) {
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        NSMutableArray<NSURL *> *urls = [NSMutableArray arrayWithCapacity:count];
        for (size_t i = 0; i < count; i++) {
            if (!paths[i]) continue;
            NSString *p = [NSString stringWithUTF8String:paths[i]];
            if (p.length > 0) {
                [urls addObject:[NSURL fileURLWithPath:p]];
            }
        }
        if (urls.count == 0) {
            return (int64_t)pb.changeCount;
        }
        [pb clearContents];
        [pb writeObjects:urls];
        if (mark_own_source) {
            mark_pasteboard_own_source(pb);
        }
        return (int64_t)pb.changeCount;
    }
}

// ---------------------------------------------------------------------------
// Menu bar status item (NSStatusItem + NSMenu) & desktop helpers
// ---------------------------------------------------------------------------

static NSImage *create_gliff_menubar_icon(void) {
    NSSize size = NSMakeSize(18.0, 18.0);
    NSImage *img = [NSImage imageWithSize:size
                                  flipped:NO
                           drawingHandler:^BOOL(NSRect dstRect) {
        (void)dstRect;
        [[NSColor blackColor] setStroke];
        [[NSColor blackColor] setFill];

        // Monitor bezel (rounded rectangle matching Gliff's screen silhouette).
        NSBezierPath *screen = [NSBezierPath bezierPathWithRoundedRect:NSMakeRect(1.5, 5.2, 15.0, 10.8)
                                                               xRadius:2.2
                                                               yRadius:2.2];
        [screen setLineWidth:1.6];
        [screen stroke];

        // Monitor stand neck and base.
        NSRectFill(NSMakeRect(8.1, 2.7, 1.8, 2.5));
        NSBezierPath *base = [NSBezierPath bezierPathWithRoundedRect:NSMakeRect(5.2, 1.4, 7.6, 1.5)
                                                             xRadius:0.75
                                                             yRadius:0.75];
        [base fill];

        // Crisp pointer cursor inside the monitor screen.
        NSBezierPath *ptr = [NSBezierPath bezierPath];
        [ptr moveToPoint:NSMakePoint(7.2, 13.7)];
        [ptr lineToPoint:NSMakePoint(7.2, 7.6)];
        [ptr lineToPoint:NSMakePoint(9.0, 9.2)];
        [ptr lineToPoint:NSMakePoint(10.3, 7.2)];
        [ptr lineToPoint:NSMakePoint(11.6, 7.9)];
        [ptr lineToPoint:NSMakePoint(10.3, 9.9)];
        [ptr lineToPoint:NSMakePoint(12.5, 9.9)];
        [ptr closePath];
        [ptr fill];

        return YES;
    }];
    [img setTemplate:YES];
    return img;
}

@interface GliffTrayController : NSObject <NSMenuDelegate, NSApplicationDelegate>
@property (nonatomic, strong) NSStatusItem *statusItem;
@property (nonatomic, strong) NSMenu *menu;
@property (nonatomic, assign) GliffTrayMenuOpenCallback onMenuOpen;
@property (nonatomic, assign) GliffTrayActionCallback onAction;
@property (nonatomic, assign) void *ctx;
@end

static NSString *resolve_gliff_app_bundle_path(void) {
    NSString *bundlePath = [[NSBundle mainBundle] bundlePath];
    if (bundlePath && [bundlePath.pathExtension isEqualToString:@"app"]) {
        NSString *clientBin = [bundlePath stringByAppendingPathComponent:@"Contents/MacOS/gliff"];
        if ([[NSFileManager defaultManager] isExecutableFileAtPath:clientBin]) {
            return bundlePath;
        }
    }
    NSArray<NSString *> *candidates = @[
        @"/Applications/Gliff.app",
        [NSHomeDirectory() stringByAppendingPathComponent:@"Applications/Gliff.app"],
    ];
    for (NSString *cand in candidates) {
        NSString *clientBin = [cand stringByAppendingPathComponent:@"Contents/MacOS/gliff"];
        if ([[NSFileManager defaultManager] isExecutableFileAtPath:clientBin]) {
            return cand;
        }
    }
    return nil;
}

static BOOL focus_running_gliff_client_on_main(void) {
    pid_t selfPid = getpid();
    NSArray<NSRunningApplication *> *apps = [[NSWorkspace sharedWorkspace] runningApplications];
    BOOL found = NO;
    for (NSRunningApplication *app in apps) {
        if (app.processIdentifier == selfPid || app.terminated) {
            continue;
        }
        NSString *exeName = app.executableURL.lastPathComponent;
        BOOL isGliffBin = exeName && [exeName isEqualToString:@"gliff-bin"];
        BOOL isOtherGliffBundleProc =
            app.bundleIdentifier &&
            [app.bundleIdentifier isEqualToString:@"com.omacom.gliff"] &&
            !(exeName && [exeName isEqualToString:@"gliff-osx"]);
        if (!isGliffBin && !isOtherGliffBundleProc) {
            continue;
        }
        found = YES;
        #pragma clang diagnostic push
        #pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [app activateWithOptions:NSApplicationActivateIgnoringOtherApps];
        #pragma clang diagnostic pop
    }
    if (found) {
        // Wake any Gliff client currently minimized to the menu bar tray.
        [[NSDistributedNotificationCenter defaultCenter]
            postNotificationName:@"com.omacom.gliff.showWindow"
                          object:nil
                        userInfo:nil
              deliverImmediately:YES];
    }
    return found;
}

static void launch_new_gliff_client_instance(void) {
    NSString *appPath = resolve_gliff_app_bundle_path();
    if (!appPath) {
        return;
    }
    NSTask *task = [[NSTask alloc] init];
    task.executableURL = [NSURL fileURLWithPath:@"/usr/bin/open"];
    task.arguments = @[ @"-n", appPath ];
    NSError *err = nil;
    [task launchAndReturnError:&err];
}

static void gliff_open_or_focus_client_on_main(void) {
    @autoreleasepool {
        if (!focus_running_gliff_client_on_main()) {
            launch_new_gliff_client_instance();
        }
    }
}

@implementation GliffTrayController

- (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)flag {
    (void)sender;
    (void)flag;
    // In the unified Gliff.app bundle, LaunchServices delivers Finder/Spotlight/
    // `open /Applications/Gliff.app` reopen events to the already-running
    // `gliff-osx` server process. Forward them to the GTK client window (or
    // launch a fresh `gliff` client instance if none is running).
    gliff_open_or_focus_client_on_main();
    return NO;
}

- (void)menuNeedsUpdate:(NSMenu *)menu {
    (void)menu;
    if (self.onMenuOpen) {
        self.onMenuOpen(self.ctx);
    }
}

- (void)handleAction:(id)sender {
    if (!self.onAction || ![sender isKindOfClass:[NSMenuItem class]]) {
        return;
    }
    NSInteger tag = ((NSMenuItem *)sender).tag;
    if (tag > 0) {
        self.onAction(self.ctx, (int32_t)tag);
    }
}

@end

static GliffTrayController *g_tray = nil;

static void stop_nsapp_on_main(void) {
    if (g_tray && g_tray.statusItem) {
        [[NSStatusBar systemStatusBar] removeStatusItem:g_tray.statusItem];
        g_tray.statusItem = nil;
    }
    [NSApp stop:nil];
    NSEvent *wake = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                       location:NSZeroPoint
                                  modifierFlags:0
                                      timestamp:0
                                   windowNumber:0
                                        context:nil
                                        subtype:0
                                          data1:0
                                          data2:0];
    if (wake) {
        [NSApp postEvent:wake atStart:YES];
    }
}

void gliff_tray_run(
    GliffTrayMenuOpenCallback on_menu_open,
    GliffTrayActionCallback on_action,
    void *ctx
) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];

        GliffTrayController *ctrl = [[GliffTrayController alloc] init];
        ctrl.onMenuOpen = on_menu_open;
        ctrl.onAction = on_action;
        ctrl.ctx = ctx;
        app.delegate = ctrl;

        NSStatusItem *item = [[NSStatusBar systemStatusBar]
            statusItemWithLength:NSVariableStatusItemLength];
        NSStatusBarButton *btn = item.button;
        if (btn) {
            btn.image = create_gliff_menubar_icon();
            btn.imagePosition = NSImageLeft;
            btn.toolTip = @"Gliff Server";
        }

        NSMenu *menu = [[NSMenu alloc] initWithTitle:@"Gliff Server"];
        menu.autoenablesItems = NO;
        menu.delegate = ctrl;
        item.menu = menu;

        ctrl.statusItem = item;
        ctrl.menu = menu;
        g_tray = ctrl;

        // Clean shutdown on SIGTERM / SIGINT (e.g. launchctl bootout or Ctrl-C).
        signal(SIGTERM, SIG_IGN);
        signal(SIGINT, SIG_IGN);
        dispatch_source_t sigTerm = dispatch_source_create(
            DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(sigTerm, ^{
            stop_nsapp_on_main();
        });
        dispatch_resume(sigTerm);

        dispatch_source_t sigInt = dispatch_source_create(
            DISPATCH_SOURCE_TYPE_SIGNAL, SIGINT, 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(sigInt, ^{
            stop_nsapp_on_main();
        });
        dispatch_resume(sigInt);

        // Populate initial badge/tooltip once AppKit finishes launching.
        dispatch_async(dispatch_get_main_queue(), ^{
            if (g_tray && g_tray.onMenuOpen) {
                g_tray.onMenuOpen(g_tray.ctx);
            }
        });

        [app finishLaunching];
        [app run];

        dispatch_source_cancel(sigTerm);
        dispatch_source_cancel(sigInt);
        if (g_tray && g_tray.statusItem) {
            [[NSStatusBar systemStatusBar] removeStatusItem:g_tray.statusItem];
            g_tray.statusItem = nil;
        }
        app.delegate = nil;
        g_tray = nil;
    }
}

void gliff_tray_stop(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        stop_nsapp_on_main();
    });
}

void gliff_tray_set_badge(int32_t active_sessions, int32_t perms_ok, const char *tooltip) {
    NSString *tip = tooltip ? [NSString stringWithUTF8String:tooltip] : @"Gliff Server";
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!g_tray || !g_tray.statusItem) {
            return;
        }
        NSStatusBarButton *btn = g_tray.statusItem.button;
        if (!btn) {
            return;
        }
        if (active_sessions > 0) {
            btn.title = [NSString stringWithFormat:@" %d", active_sessions];
        } else if (!perms_ok) {
            btn.title = @" !";
        } else {
            btn.title = @"";
        }
        if (tip) {
            btn.toolTip = tip;
        }
    });
}

void gliff_tray_menu_clear(void) {
    if (!g_tray || !g_tray.menu) {
        return;
    }
    [g_tray.menu removeAllItems];
}

void gliff_tray_menu_add_item(
    const char *title,
    int32_t action_id,
    int32_t enabled,
    int32_t checked
) {
    if (!g_tray || !g_tray.menu || !title) {
        return;
    }
    NSString *nsTitle = [NSString stringWithUTF8String:title];
    if (!nsTitle) {
        return;
    }
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:nsTitle
                                                  action:(action_id > 0 ? @selector(handleAction:) : nil)
                                           keyEquivalent:@""];
    item.target = (action_id > 0) ? g_tray : nil;
    item.tag = (NSInteger)action_id;
    item.enabled = (enabled != 0);
    item.state = checked ? NSControlStateValueOn : NSControlStateValueOff;
    [g_tray.menu addItem:item];
}

void gliff_tray_menu_add_separator(void) {
    if (!g_tray || !g_tray.menu) {
        return;
    }
    [g_tray.menu addItem:[NSMenuItem separatorItem]];
}

void gliff_open_url(const char *url) {
    if (!url) return;
    NSString *s = [NSString stringWithUTF8String:url];
    if (!s) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        NSURL *u = [NSURL URLWithString:s];
        if (u) {
            [[NSWorkspace sharedWorkspace] openURL:u];
        }
    });
}

void gliff_open_path(const char *path) {
    if (!path) return;
    NSString *s = [NSString stringWithUTF8String:path];
    if (!s) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        NSURL *u = [NSURL fileURLWithPath:s];
        if (u) {
            [[NSWorkspace sharedWorkspace] openURL:u];
        }
    });
}

void gliff_show_client_window(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        gliff_open_or_focus_client_on_main();
    });
}

void gliff_notify_info(const char *title, const char *message, uint32_t timeout_secs) {
    @autoreleasepool {
        if (!title || !message) return;
        CFStringRef cfTitle = CFStringCreateWithCString(NULL, title, kCFStringEncodingUTF8);
        CFStringRef cfMsg = CFStringCreateWithCString(NULL, message, kCFStringEncodingUTF8);
        if (!cfTitle || !cfMsg) {
            if (cfTitle) CFRelease(cfTitle);
            if (cfMsg) CFRelease(cfMsg);
            return;
        }
        CFUserNotificationDisplayNotice(
            (CFTimeInterval)timeout_secs,
            kCFUserNotificationNoteAlertLevel,
            NULL,
            NULL,
            NULL,
            cfTitle,
            cfMsg,
            CFSTR("OK")
        );
        CFRelease(cfTitle);
        CFRelease(cfMsg);
    }
}
