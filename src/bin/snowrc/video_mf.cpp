#define NOMINMAX
#include <windows.h>
#include <wrl/client.h>
#include <d3d11.h>
#include <dxgi1_2.h>
#include <GL/gl.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mferror.h>
#include <mftransform.h>
#include <codecapi.h>
#include <wmcodecdsp.h>
#include <algorithm>
#include <vector>
#include <memory>
#include <new>
#include <cstring>
#if defined(_M_X64)
#include <intrin.h>
#include <tmmintrin.h>
#endif

using Microsoft::WRL::ComPtr;
static thread_local int error_line;
static thread_local HRESULT error_hresult = S_OK;
static thread_local const char *error_operation = "";
static thread_local char encoder_adapter[512] = "not selected";
static thread_local const char *capture_backend = "not selected";
extern "C" const char *snow_codec_capture_backend() { return capture_backend; }
extern "C" int snow_codec_error_line() { return error_line; }
extern "C" int snow_codec_error_hresult() { return static_cast<int>(error_hresult); }
extern "C" const char *snow_codec_error_operation() { return error_operation; }
extern "C" const char *snow_codec_encoder_adapter() { return encoder_adapter; }
static void reset_error() { error_line = 0; error_hresult = S_OK; error_operation = ""; }
#define CHECK(call)                                                                                          \
    do {                                                                                                     \
        HRESULT hr_ = (call);                                                                                \
        if (FAILED(hr_)) {                                                                                   \
            if (!error_line) {                                                                               \
                error_line = __LINE__; error_hresult = hr_; error_operation = #call;                           \
            }                                                                                                \
            return hr_;                                                                                      \
        }                                                                                                    \
    } while (0)

namespace {
HRESULT media_type(GUID subtype, UINT w, UINT h, UINT fps, IMFMediaType **out) {
    ComPtr<IMFMediaType> t;
    CHECK(MFCreateMediaType(&t));
    CHECK(t->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
    CHECK(t->SetGUID(MF_MT_SUBTYPE, subtype));
    CHECK(t->SetUINT32(MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601));
    CHECK(t->SetUINT32(MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235));
    CHECK(t->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
    CHECK(MFSetAttributeSize(t.Get(), MF_MT_FRAME_SIZE, w, h));
    CHECK(MFSetAttributeRatio(t.Get(), MF_MT_FRAME_RATE, fps, 1));
    CHECK(MFSetAttributeRatio(t.Get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
    return t.CopyTo(out);
}

void option(IMFTransform *transform, const GUID &key, ULONG number, bool boolean = false) {
    ComPtr<ICodecAPI> api;
    if (FAILED(transform->QueryInterface(IID_PPV_ARGS(&api))))
        return;
    VARIANT value{};
    if (boolean) {
        value.vt = VT_BOOL;
        value.boolVal = number ? VARIANT_TRUE : VARIANT_FALSE;
    } else {
        value.vt = VT_UI4;
        value.ulVal = number;
    }
    api->SetValue(&key, &value);
}

struct Codec {
    ComPtr<IMFTransform> transform;
    ComPtr<IMFMediaEventGenerator> events;
    DWORD in = 0, out = 0;
    unsigned need = 0, ready = 0;
    UINT w = 0, h = 0, fps = 0;
    HRESULT streams() {
        HRESULT hr = transform->GetStreamIDs(1, &in, 1, &out);
        if (hr != E_NOTIMPL)
            CHECK(hr);
        return S_OK;
    }
    HRESULT begin() {
        CHECK(transform->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0));
        return transform->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
    }
    HRESULT poll() {
        if (!events)
            return S_OK;
        for (int i = 0; i < 32; ++i) {
            ComPtr<IMFMediaEvent> event;
            HRESULT hr = events->GetEvent(MF_EVENT_FLAG_NO_WAIT, &event);
            if (hr == MF_E_NO_EVENTS_AVAILABLE)
                break;
            CHECK(hr);
            MediaEventType type;
            CHECK(event->GetType(&type));
            HRESULT status;
            CHECK(event->GetStatus(&status));
            CHECK(status);
            if (type == METransformNeedInput)
                ++need;
            if (type == METransformHaveOutput)
                ++ready;
        }
        return S_OK;
    }
    HRESULT output(ComPtr<IMFSample> &sample) {
        MFT_OUTPUT_STREAM_INFO info{};
        CHECK(transform->GetOutputStreamInfo(out, &info));
        if (!(info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES)) {
            ComPtr<IMFMediaBuffer> buffer;
            if (info.cbSize > 128u * 1024 * 1024)
                return E_INVALIDARG;
            CHECK(MFCreateAlignedMemoryBuffer(std::max<DWORD>(info.cbSize, 1), info.cbAlignment, &buffer));
            CHECK(MFCreateSample(&sample));
            CHECK(sample->AddBuffer(buffer.Get()));
        }
        MFT_OUTPUT_DATA_BUFFER data{};
        data.dwStreamID = out;
        data.pSample = sample.Get();
        DWORD flags = 0;
        HRESULT hr = transform->ProcessOutput(0, 1, &data, &flags);
        if (data.pEvents)
            data.pEvents->Release();
        if (data.pSample && data.pSample != sample.Get())
            sample.Attach(data.pSample);
        return hr;
    }
};

struct Runtime {
    HRESULT com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    HRESULT mf = FAILED(com) ? com : MFStartup(MF_VERSION);
    ~Runtime() {
        if (SUCCEEDED(mf))
            MFShutdown();
        if (SUCCEEDED(com))
            CoUninitialize();
    }
};

// Some hybrid GPUs and desktop modes reject DXGI duplication even when an
// H.264 encoder is available. Keep capture separate from codec availability.
// This path uploads raw BGRA to the same GPU encoder; it never sends JPEG.
struct GdiDesktop {
    HDC screen = nullptr, memory = nullptr;
    HBITMAP bitmap = nullptr;
    HGDIOBJ original = nullptr;
    void *pixels = nullptr;
    ~GdiDesktop() {
        if (original) SelectObject(memory, original);
        if (bitmap) DeleteObject(bitmap);
        if (memory) DeleteDC(memory);
        if (screen) ReleaseDC(nullptr, screen);
    }
    HRESULT init(UINT width, UINT height) {
        screen = GetDC(nullptr);
        if (!screen) return E_FAIL;
        memory = CreateCompatibleDC(screen);
        if (!memory) return E_OUTOFMEMORY;
        BITMAPINFO info{};
        info.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -static_cast<LONG>(height);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        bitmap = CreateDIBSection(screen, &info, DIB_RGB_COLORS, &pixels, nullptr, 0);
        if (!bitmap || !pixels) return E_OUTOFMEMORY;
        original = SelectObject(memory, bitmap);
        if (!original || original == HGDI_ERROR) return E_FAIL;
        SetStretchBltMode(memory, COLORONCOLOR);
        return S_OK;
    }
    HRESULT read(UINT width, UINT height, const RECT &source) {
        // Match physical source pixels regardless of service DPI defaults.
        auto previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        BOOL ok = StretchBlt(memory, 0, 0, width, height, screen, source.left, source.top,
                             source.right - source.left, source.bottom - source.top, SRCCOPY | CAPTUREBLT);
        DWORD error = ok ? 0 : GetLastError();
        GdiFlush();
        if (previous) SetThreadDpiAwarenessContext(previous);
        return ok ? S_OK : (error ? HRESULT_FROM_WIN32(error) : E_FAIL);
    }
};

struct Encoder {
    Runtime platform;
    ComPtr<ID3D11Device> gpu;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IDXGIOutputDuplication> duplication;
    ComPtr<ID3D11VideoDevice> video;
    ComPtr<ID3D11VideoContext> processor_context;
    ComPtr<ID3D11VideoProcessorEnumerator> formats;
    ComPtr<ID3D11VideoProcessor> processor;
    ComPtr<IMFDXGIDeviceManager> manager;
    Codec codec;
    bool refresh = false;
    LONGLONG last_desktop_pts = 0;
    LARGE_INTEGER frequency{};
    UINT w = 0, h = 0, source_w = 0, source_h = 0;
    std::vector<BYTE> bytes;
    std::unique_ptr<GdiDesktop> gdi;
    RECT desktop_rect{};
    HRESULT init(UINT max_w, UINT max_h, UINT fps, UINT bitrate, bool camera, bool force_gdi = false) {
        CHECK(platform.mf);
        capture_backend = camera ? "raw-rgb" : "dxgi";
        if (force_gdi && !camera) gdi = std::make_unique<GdiDesktop>();
        if (!QueryPerformanceFrequency(&frequency) || frequency.QuadPart <= 0)
            return E_FAIL;
        // Match the primary output on hybrid systems rather than assuming adapter zero.
        ComPtr<IDXGIFactory1> factory;
        CHECK(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
        ComPtr<IDXGIAdapter1> adapter;
        ComPtr<IDXGIOutput1> output;
        for (UINT a = 0; !output; ++a) {
            adapter.Reset();
            CHECK(factory->EnumAdapters1(a, &adapter));
            for (UINT o = 0;; ++o) {
                ComPtr<IDXGIOutput> candidate;
                if (FAILED(adapter->EnumOutputs(o, &candidate)))
                    break;
                DXGI_OUTPUT_DESC desc{};
                CHECK(candidate->GetDesc(&desc));
                auto rect = desc.DesktopCoordinates;
                if (desc.AttachedToDesktop && rect.left == 0 && rect.top == 0) {
                    if (!camera && desc.Rotation != DXGI_MODE_ROTATION_IDENTITY)
                        gdi = std::make_unique<GdiDesktop>();
                    CHECK(candidate.As(&output));
                    source_w = rect.right;
                    source_h = rect.bottom;
                    desktop_rect = rect;
                    break;
                }
            }
        }
        if (camera) {
            source_w = max_w;
            source_h = max_h;
        }
        if (!source_w || !source_h)
            return E_FAIL;
        DXGI_ADAPTER_DESC1 adapter_description{};
        if (SUCCEEDED(adapter->GetDesc1(&adapter_description)))
            WideCharToMultiByte(CP_UTF8, 0, adapter_description.Description, -1,
                                encoder_adapter, sizeof(encoder_adapter), nullptr, nullptr);
        double scale = std::min({1.0, double(max_w) / source_w, double(max_h) / source_h});
        w = UINT(source_w * scale + 0.000001) & ~1u;
        h = UINT(source_h * scale + 0.000001) & ~1u;
        if (!w || !h)
            return E_INVALIDARG;
        CHECK(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
                                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr,
                                0, D3D11_SDK_VERSION, &gpu, nullptr, &context));
        ComPtr<ID3D10Multithread> threads;
        CHECK(context.As(&threads));
        threads->SetMultithreadProtected(TRUE);
        if (!camera) {
            if (!gdi) {
                HRESULT duplicated = output->DuplicateOutput(gpu.Get(), &duplication);
                if (duplicated == DXGI_ERROR_UNSUPPORTED)
                    gdi = std::make_unique<GdiDesktop>();
                else if (FAILED(duplicated)) {
                    error_line = __LINE__; error_hresult = duplicated;
                    error_operation = "output->DuplicateOutput";
                    return duplicated;
                }
            }
            if (gdi) { capture_backend = "gdi-bgra"; CHECK(gdi->init(w, h)); }
        }
        CHECK(gpu.As(&video));
        CHECK(context.As(&processor_context));
        D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc{};
        desc.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
        desc.InputFrameRate = desc.OutputFrameRate = {fps, 1};
        desc.InputWidth = gdi ? w : source_w;
        desc.InputHeight = gdi ? h : source_h;
        desc.OutputWidth = w;
        desc.OutputHeight = h;
        desc.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
        CHECK(video->CreateVideoProcessorEnumerator(&desc, &formats));
        CHECK(video->CreateVideoProcessor(formats.Get(), 0, &processor));
        D3D11_VIDEO_PROCESSOR_COLOR_SPACE rgb{}, yuv{};
        rgb.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
        yuv.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
        processor_context->VideoProcessorSetStreamColorSpace(processor.Get(), 0, &rgb);
        processor_context->VideoProcessorSetOutputColorSpace(processor.Get(), &yuv);
        UINT token;
        CHECK(MFCreateDXGIDeviceManager(&token, &manager));
        CHECK(manager->ResetDevice(gpu.Get(), token));
        MFT_REGISTER_TYPE_INFO input{MFMediaType_Video, MFVideoFormat_NV12};
        MFT_REGISTER_TYPE_INFO encoded{MFMediaType_Video, MFVideoFormat_H264};
        IMFActivate **devices = nullptr;
        UINT count = 0;
        // Bind the transform to the same adapter as its DXGI device manager.
        // Enumerating all GPUs first can activate an incompatible transform.
        using Enum2 = HRESULT(WINAPI *)(GUID, UINT32, const MFT_REGISTER_TYPE_INFO *,
            const MFT_REGISTER_TYPE_INFO *, IMFAttributes *, IMFActivate ***, UINT32 *);
        auto enumerate = reinterpret_cast<Enum2>(GetProcAddress(GetModuleHandleW(L"mfplat.dll"), "MFTEnum2"));
        HRESULT listed = E_NOTIMPL;
        if (enumerate) {
            ComPtr<IMFAttributes> attributes;
            CHECK(MFCreateAttributes(&attributes, 1));
            CHECK(attributes->SetBlob(MFT_ENUM_ADAPTER_LUID,
                reinterpret_cast<const BYTE *>(&adapter_description.AdapterLuid), sizeof(LUID)));
            listed = enumerate(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                &input, &encoded, attributes.Get(), &devices, &count);
        }
        if (!enumerate || listed == E_NOTIMPL) {
            CHECK(MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                            &input, &encoded, &devices, &count));
        } else CHECK(listed);
        HRESULT result = MF_E_TOPO_CODEC_NOT_FOUND;
        for (UINT i = 0; i < count; ++i) {
            if (FAILED(result)) {
                reset_error();
                codec = Codec{};
                result = devices[i]->ActivateObject(IID_PPV_ARGS(&codec.transform));
                if (SUCCEEDED(result))
                    result = configure(fps, bitrate);
                if (FAILED(result))
                    devices[i]->ShutdownObject();
            }
            devices[i]->Release();
        }
        CoTaskMemFree(devices);
        return result;
    }
    HRESULT configure(UINT fps, UINT bitrate) {
        ComPtr<IMFAttributes> attrs;
        CHECK(codec.transform->GetAttributes(&attrs));
        CHECK(attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE));
        attrs->SetUINT32(MF_LOW_LATENCY, TRUE);
        if (MFGetAttributeUINT32(attrs.Get(), MF_TRANSFORM_ASYNC, FALSE))
            CHECK(codec.transform.As(&codec.events));
        CHECK(codec.streams());
        CHECK(codec.transform->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,
                                              reinterpret_cast<ULONG_PTR>(manager.Get())));
        option(codec.transform.Get(), CODECAPI_AVLowLatencyMode, 1, true);
        option(codec.transform.Get(), CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        option(codec.transform.Get(), CODECAPI_AVEncMPVGOPSize, fps);
        ComPtr<IMFMediaType> type;
        CHECK(media_type(MFVideoFormat_H264, w, h, fps, &type));
        CHECK(type->SetUINT32(MF_MT_AVG_BITRATE, bitrate));
        CHECK(type->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base));
        CHECK(codec.transform->SetOutputType(codec.out, type.Get(), 0));
        type.Reset();
        CHECK(media_type(MFVideoFormat_NV12, w, h, fps, &type));
        CHECK(codec.transform->SetInputType(codec.in, type.Get(), 0));
        codec.fps = fps;
        return codec.begin();
    }
    HRESULT capture(LONGLONG pts) {
        if (gdi) {
            CHECK(gdi->read(w, h, desktop_rect));
            CHECK(input_texture(w, h));
            context->UpdateSubresource(input.Get(), 0, nullptr, gdi->pixels, w * 4, 0);
            return submit(input.Get(), pts);
        }
        DXGI_OUTDUPL_FRAME_INFO info{};
        ComPtr<IDXGIResource> resource;
        HRESULT hr = duplication->AcquireNextFrame(0, &info, &resource);
        if (hr == DXGI_ERROR_WAIT_TIMEOUT) {
            // A receiver that lost its reference frame also needs an IDR on a static screen.
            return refresh && last_desktop_pts ? submit(input.Get(), last_desktop_pts) : S_FALSE;
        }
        CHECK(hr);
        struct Release {
            IDXGIOutputDuplication *p;
            ~Release() { p->ReleaseFrame(); }
        } release{duplication.Get()};
        if (!info.LastPresentTime.QuadPart && last_desktop_pts) {
            return refresh ? submit(input.Get(), last_desktop_pts) : S_FALSE;
        }
        ComPtr<ID3D11Texture2D> source;
        CHECK(resource.As(&source));
        CHECK(input_texture(source_w, source_h));
        context->CopyResource(input.Get(), source.Get());
        const auto ticks = info.LastPresentTime.QuadPart;
        last_desktop_pts = ticks ? (ticks / frequency.QuadPart) * 10000000 +
                                       (ticks % frequency.QuadPart) * 10000000 / frequency.QuadPart
                                 : pts;
        return submit(input.Get(), last_desktop_pts);
    }
    HRESULT camera_frame(const BYTE *rgb, LONGLONG pts) {
        size_t count = size_t(w) * h;
        camera_pixels.resize(count);
        size_t i = 0;
#if defined(_M_X64)
        static const bool ssse3 = [] {
            int cpu[4];
            __cpuid(cpu, 1);
            return (cpu[2] & (1 << 9)) != 0;
        }();
        if (ssse3) {
            const auto shuffle = _mm_setr_epi8(2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1);
            const auto alpha = _mm_set1_epi32(static_cast<int>(0xff000000u));
            for (; i + 5 < count; i += 4) {
                const auto src = _mm_loadu_si128(reinterpret_cast<const __m128i *>(rgb + 3 * i));
                const auto bgra = _mm_or_si128(_mm_shuffle_epi8(src, shuffle), alpha);
                _mm_storeu_si128(reinterpret_cast<__m128i *>(&camera_pixels[i]), bgra);
            }
        }
#endif
        for (; i < count; ++i)
            camera_pixels[i] =
                0xff000000u | (UINT(rgb[3 * i]) << 16) | (UINT(rgb[3 * i + 1]) << 8) | rgb[3 * i + 2];
        CHECK(input_texture(w, h));
        context->UpdateSubresource(input.Get(), 0, nullptr, camera_pixels.data(), w * 4, 0);
        return submit(input.Get(), pts);
    }
    ComPtr<ID3D11Texture2D> input;
    ComPtr<ID3D11VideoProcessorInputView> input_view;
    HRESULT input_texture(UINT width, UINT height) {
        if (input)
            return S_OK;
        D3D11_TEXTURE2D_DESC desc{};
        desc.Width = width;
        desc.Height = height;
        desc.ArraySize = desc.MipLevels = desc.SampleDesc.Count = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.BindFlags = D3D11_BIND_RENDER_TARGET;
        return gpu->CreateTexture2D(&desc, nullptr, &input);
    }
    std::vector<UINT> camera_pixels;
    HRESULT submit(ID3D11Texture2D *source, LONGLONG pts) {
        ComPtr<ID3D11Texture2D> nv12;
        D3D11_TEXTURE2D_DESC dst{};
        dst.Width = w;
        dst.Height = h;
        dst.ArraySize = dst.MipLevels = dst.SampleDesc.Count = 1;
        dst.Format = DXGI_FORMAT_NV12;
        dst.BindFlags = D3D11_BIND_RENDER_TARGET;
        CHECK(gpu->CreateTexture2D(&dst, nullptr, &nv12));
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC iv{};
        iv.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        if (!input_view)
            CHECK(video->CreateVideoProcessorInputView(source, formats.Get(), &iv, &input_view));
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ov{};
        ov.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        ComPtr<ID3D11VideoProcessorOutputView> out;
        CHECK(video->CreateVideoProcessorOutputView(nv12.Get(), formats.Get(), &ov, &out));
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = input_view.Get();
        CHECK(processor_context->VideoProcessorBlt(processor.Get(), out.Get(), 0, 1, &stream));
        ComPtr<IMFMediaBuffer> buffer;
        CHECK(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D), nv12.Get(), 0, FALSE, &buffer));
        ComPtr<IMFSample> sample;
        CHECK(MFCreateSample(&sample));
        CHECK(sample->AddBuffer(buffer.Get()));
        CHECK(sample->SetSampleTime(pts));
        CHECK(sample->SetSampleDuration(10000000 / codec.fps));
        CHECK(codec.transform->ProcessInput(codec.in, sample.Get(), 0));
        if (codec.need)
            --codec.need;
        refresh = false;
        return S_OK;
    }
    void wait_for_driver(LONGLONG remaining) const {
        if (remaining > frequency.QuadPart / 600)
            Sleep(1);
        else
            SwitchToThread();
    }
    HRESULT tick(LONGLONG input_pts, bool idr, UINT bitrate, LONGLONG *pts, const BYTE *rgb) {
        if (idr) {
            refresh = true;
            option(codec.transform.Get(), CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
        if (bitrate)
            option(codec.transform.Get(), CODECAPI_AVEncCommonMeanBitRate, bitrate);
        CHECK(codec.poll());
        bool have_output = false;
        if (codec.events && codec.ready) {
            --codec.ready;
            HRESULT hr = read_output(pts);
            CHECK(hr);
            have_output = (hr == S_OK);
            // Some drivers issue NeedInput only after consuming the previous
            // output sample. Drain before feeding this capture interval.
            CHECK(codec.poll());
        }
        // Some drivers deliver a new input credit asynchronously after output.
        // Waiting briefly here avoids dropping an entire 8.33 ms capture period.
        if (codec.events && !codec.need) {
            LARGE_INTEGER now{};
            QueryPerformanceCounter(&now);
            const auto until = now.QuadPart + frequency.QuadPart / (codec.fps > 60 ? 278 : 800);
            do {
                wait_for_driver(until - now.QuadPart);
                CHECK(codec.poll());
                if (codec.ready && !have_output) {
                    --codec.ready;
                    auto hr = read_output(pts);
                    CHECK(hr);
                    have_output = hr == S_OK;
                }
                QueryPerformanceCounter(&now);
            } while (!codec.need && now.QuadPart < until);
        }
        bool submitted = false;
        if (!codec.events || codec.need) {
            HRESULT hr = rgb ? camera_frame(rgb, input_pts) : capture(input_pts);
            submitted = hr == S_OK;
            if (hr != MF_E_NOTACCEPTING)
                CHECK(hr);
        }
        if (have_output)
            return S_OK;
        CHECK(codec.poll());
        // A high-refresh receiver can use the encoded frame immediately instead
        // of paying for another capture interval while the result sits ready.
        if (submitted && codec.fps > 60 && codec.events && !codec.ready) {
            LARGE_INTEGER now{};
            QueryPerformanceCounter(&now);
            const auto until = now.QuadPart + frequency.QuadPart / 250;
            do {
                wait_for_driver(until - now.QuadPart);
                CHECK(codec.poll());
                QueryPerformanceCounter(&now);
            } while (!codec.ready && now.QuadPart < until);
        }
        if (codec.events && !codec.ready)
            return S_FALSE;
        if (codec.ready)
            --codec.ready;
        return read_output(pts);
    }
    HRESULT read_output(LONGLONG *pts) {
        ComPtr<IMFSample> sample;
        HRESULT hr = codec.output(sample);
        if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT)
            return S_FALSE;
        CHECK(hr);
        if (!sample)
            return S_FALSE;
        CHECK(sample->GetSampleTime(pts));
        ComPtr<IMFMediaBuffer> buf;
        CHECK(sample->ConvertToContiguousBuffer(&buf));
        BYTE *p;
        DWORD len;
        CHECK(buf->GetCurrentLength(&len));
        if (!len || len > 12 * 1024 * 1024)
            return E_INVALIDARG;
        bytes.resize(len);
        CHECK(buf->Lock(&p, nullptr, nullptr));
        memcpy(bytes.data(), p, len);
        return buf->Unlock();
    }
};
} // namespace

extern "C" void *snow_encoder_new(unsigned w, unsigned h, unsigned fps, unsigned bps, unsigned *native_w,
                                  unsigned *native_h, int camera) {
    reset_error();
    strcpy_s(encoder_adapter, "not selected");
    try {
    auto p = std::unique_ptr<Encoder>(new (std::nothrow) Encoder);
    HRESULT hr = p ? p->init(w, h, fps, bps, camera == 1, camera == 2) : E_OUTOFMEMORY;
    if (FAILED(hr)) {
        error_hresult = hr;
        if (!error_line) { error_line = __LINE__; error_operation = "Encoder::init"; }
        return nullptr;
    }
    *native_w = p->source_w;
    *native_h = p->source_h;
    return p.release();
    } catch (const std::bad_alloc &) {
        error_hresult = E_OUTOFMEMORY; error_line = __LINE__; error_operation = "Encoder::init allocation";
        return nullptr;
    }
}
extern "C" int snow_encoder_tick(void *handle, long long time, int idr, unsigned bitrate, long long *pts,
                                 const BYTE **data, unsigned *length, const BYTE *rgb) {
    auto &p = *static_cast<Encoder *>(handle);
    try {
        reset_error();
        auto hr = p.tick(time, idr != 0, bitrate, pts, rgb);
        if (hr == S_OK) {
            *data = p.bytes.data();
            *length = static_cast<unsigned>(p.bytes.size());
        }
        return hr;
    } catch (const std::bad_alloc &) {
        return E_OUTOFMEMORY;
    }
}
extern "C" void snow_encoder_close(void *handle) { delete static_cast<Encoder *>(handle); }
namespace {
// Decoder output may belong to a small driver-owned surface pool. Copy to
// application-owned textures before handing a frame to the UI or MP4 writer.
struct Surface {
    ComPtr<ID3D11Device> gpu;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<ID3D11Texture2D> rgba, nv12;
    UINT w = 0, h = 0, left = 0, top = 0;
    // Touched only by the GL painter that owns the viewport.
    ComPtr<ID3D11VideoContext> vc;
    ComPtr<ID3D11VideoProcessor> processor;
    ComPtr<ID3D11VideoProcessorInputView> in;
    ComPtr<ID3D11VideoProcessorOutputView> out;
    HGLRC painted_context = nullptr;
    GLuint painted_texture = 0;
    HRESULT copy(ID3D11Texture2D *texture, UINT sub, UINT width, UINT height, UINT x, UINT y) {
        painted_context = nullptr;
        painted_texture = 0;
        if (!processor) {
            texture->GetDevice(&gpu);
            gpu->GetImmediateContext(&context);
            w = width;
            h = height;
            left = x;
            top = y;
            D3D11_TEXTURE2D_DESC desc{};
            texture->GetDesc(&desc);
            if (desc.Format != DXGI_FORMAT_NV12 || sub >= desc.ArraySize || x + w > desc.Width ||
                y + h > desc.Height)
                return E_INVALIDARG;
            desc.ArraySize = desc.MipLevels = 1;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET;
            desc.MiscFlags = 0;
            CHECK(gpu->CreateTexture2D(&desc, nullptr, &nv12));

            ComPtr<ID3D11VideoDevice> video;
            CHECK(gpu.As(&video));
            CHECK(context.As(&vc));
            D3D11_VIDEO_PROCESSOR_CONTENT_DESC content{};
            content.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            content.InputFrameRate = content.OutputFrameRate = {60, 1};
            content.InputWidth = desc.Width;
            content.InputHeight = desc.Height;
            content.OutputWidth = w;
            content.OutputHeight = h;
            ComPtr<ID3D11VideoProcessorEnumerator> formats;
            CHECK(video->CreateVideoProcessorEnumerator(&content, &formats));
            CHECK(video->CreateVideoProcessor(formats.Get(), 0, &processor));
            D3D11_VIDEO_PROCESSOR_COLOR_SPACE rgb{}, yuv{};
            rgb.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
            yuv.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
            vc->VideoProcessorSetStreamColorSpace(processor.Get(), 0, &yuv);
            vc->VideoProcessorSetOutputColorSpace(processor.Get(), &rgb);
            desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
            desc.Width = w;
            desc.Height = h;
            CHECK(gpu->CreateTexture2D(&desc, nullptr, &rgba));
            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC iv{};
            iv.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
            CHECK(video->CreateVideoProcessorInputView(nv12.Get(), formats.Get(), &iv, &in));
            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ov{};
            ov.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
            CHECK(video->CreateVideoProcessorOutputView(rgba.Get(), formats.Get(), &ov, &out));
            RECT src{LONG(x), LONG(y), LONG(x + w), LONG(y + h)};
            vc->VideoProcessorSetStreamSourceRect(processor.Get(), 0, TRUE, &src);
        }
        context->CopySubresourceRegion(nv12.Get(), 0, 0, 0, 0, texture, sub, nullptr);
        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = in.Get();
        return vc->VideoProcessorBlt(processor.Get(), out.Get(), 0, 1, &stream);
    }
    HRESULT download(bool rgb, BYTE *buffer, UINT size) {
        if (size != (rgb ? w * h * 4 : w * h * 3 / 2))
            return E_INVALIDARG;
        auto tex = rgb ? rgba.Get() : nv12.Get();
        D3D11_TEXTURE2D_DESC desc{};
        tex->GetDesc(&desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = desc.MiscFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        ComPtr<ID3D11Texture2D> staging;
        CHECK(gpu->CreateTexture2D(&desc, nullptr, &staging));
        context->CopyResource(staging.Get(), tex);
        D3D11_MAPPED_SUBRESOURCE mapped{};
        CHECK(context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped));
        const BYTE *base = static_cast<const BYTE *>(mapped.pData);
        UINT stride = rgb ? w * 4 : w;
        for (UINT row = 0; row < h; ++row)
            memcpy(buffer + row * stride, base + (row + (rgb ? 0 : top)) * mapped.RowPitch + (rgb ? 0 : left),
                   stride);
        if (!rgb)
            for (UINT row = 0; row < h / 2; ++row)
                memcpy(buffer + (h + row) * w, base + (desc.Height + top / 2 + row) * mapped.RowPitch + left,
                       w);
        context->Unmap(staging.Get(), 0);
        return S_OK;
    }
};

template <class T> T gl_proc(const char *name) {
    auto ptr = wglGetProcAddress(name);
    return reinterpret_cast<uintptr_t>(ptr) > 3 && ptr != reinterpret_cast<PROC>(-1)
               ? reinterpret_cast<T>(ptr)
               : nullptr;
}
// Use the active viewer GL context. Restore its bindings even when a driver
// rejects interop (e.g. the window and the decoder run on different GPUs).
bool copy_gl(Surface *s, GLuint destination) {
    const auto open = gl_proc<HANDLE(WINAPI *)(void *)>("wglDXOpenDeviceNV");
    const auto close = gl_proc<BOOL(WINAPI *)(HANDLE)>("wglDXCloseDeviceNV");
    const auto reg =
        gl_proc<HANDLE(WINAPI *)(HANDLE, void *, GLuint, GLenum, GLenum)>("wglDXRegisterObjectNV");
    const auto unreg = gl_proc<BOOL(WINAPI *)(HANDLE, HANDLE)>("wglDXUnregisterObjectNV");
    const auto lock = gl_proc<BOOL(WINAPI *)(HANDLE, GLint, HANDLE *)>("wglDXLockObjectsNV");
    const auto unlock = gl_proc<BOOL(WINAPI *)(HANDLE, GLint, HANDLE *)>("wglDXUnlockObjectsNV");
    const auto gen = gl_proc<void(APIENTRY *)(GLsizei, GLuint *)>("glGenFramebuffers");
    const auto bind = gl_proc<void(APIENTRY *)(GLenum, GLuint)>("glBindFramebuffer");
    const auto attach =
        gl_proc<void(APIENTRY *)(GLenum, GLenum, GLenum, GLuint, GLint)>("glFramebufferTexture2D");
    const auto check = gl_proc<GLenum(APIENTRY *)(GLenum)>("glCheckFramebufferStatus");
    const auto del = gl_proc<void(APIENTRY *)(GLsizei, const GLuint *)>("glDeleteFramebuffers");
    if (!open || !close || !reg || !unreg || !lock || !unlock || !gen || !bind || !attach || !check || !del)
        return false;
    HANDLE device = open(s->gpu.Get());
    if (!device)
        return false;
    GLuint tex = 0;
    glGenTextures(1, &tex);
    HANDLE object = reg(device, s->rgba.Get(), tex, GL_TEXTURE_2D, 0 /* WGL_ACCESS_READ_ONLY_NV */);
    bool copied = false;
    if (object && lock(device, 1, &object)) {
        const GLenum read = 0x8ca8, color = 0x8ce0;
        GLint previous = 0, bound = 0;
        glGetIntegerv(0x8caa, &previous);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &bound);
        GLuint fbo = 0;
        gen(1, &fbo);
        bind(read, fbo);
        attach(read, color, GL_TEXTURE_2D, tex, 0);
        if (check(read) == 0x8cd5) {
            glReadBuffer(color);
            glBindTexture(GL_TEXTURE_2D, destination);
            glCopyTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, 0, 0, s->w, s->h);
            copied = glGetError() == GL_NO_ERROR;
        }
        glBindTexture(GL_TEXTURE_2D, bound);
        bind(read, previous);
        del(1, &fbo);
        unlock(device, 1, &object);
    }
    if (object)
        unreg(device, object);
    glDeleteTextures(1, &tex);
    close(device);
    return copied;
}

struct Decoder {
    Runtime platform;
    Codec codec;
    ComPtr<ID3D11Device> gpu;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IMFDXGIDeviceManager> manager;
    std::vector<BYTE> pixels;
    UINT width = 0, height = 0, coded_w = 0, coded_h = 0, left = 0, top = 0;
    LONGLONG source_time = 0;
    std::shared_ptr<Surface> surface;
    std::vector<std::shared_ptr<Surface>> pool;
    std::vector<BYTE> padded;
    HRESULT init(bool hardware) {
        CHECK(platform.mf);
        CHECK(CoCreateInstance(CLSID_CMSH264DecoderMFT, nullptr, CLSCTX_INPROC_SERVER,
                               IID_PPV_ARGS(&codec.transform)));
        CHECK(codec.streams());
        if (hardware) {
            CHECK(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                                    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, nullptr, 0, D3D11_SDK_VERSION, &gpu,
                                    nullptr, &context));
            ComPtr<ID3D10Multithread> threads;
            CHECK(context.As(&threads));
            threads->SetMultithreadProtected(TRUE);
            UINT token;
            CHECK(MFCreateDXGIDeviceManager(&token, &manager));
            CHECK(manager->ResetDevice(gpu.Get(), token));
            CHECK(codec.transform->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,
                                                  reinterpret_cast<ULONG_PTR>(manager.Get())));
        }
        // The Microsoft decoder takes VT_UI4 here; the encoder takes VT_BOOL.
        option(codec.transform.Get(), CODECAPI_AVLowLatencyMode, 1);

        ComPtr<IMFMediaType> input;
        CHECK(MFCreateMediaType(&input));
        CHECK(input->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
        CHECK(input->SetGUID(MF_MT_SUBTYPE, MFVideoFormat_H264));
        CHECK(codec.transform->SetInputType(codec.in, input.Get(), 0));
        // The SPS supplies the real size on the first access unit.
        ComPtr<IMFMediaType> output;
        if (SUCCEEDED(codec.transform->GetOutputAvailableType(codec.out, 0, &output))) {
            GUID sub{};
            if (SUCCEEDED(output->GetGUID(MF_MT_SUBTYPE, &sub)) && sub == MFVideoFormat_NV12)
                CHECK(codec.transform->SetOutputType(codec.out, output.Get(), 0));
        }
        return codec.begin();
    }
    HRESULT choose_format() {
        for (DWORD i = 0;; ++i) {
            ComPtr<IMFMediaType> type;
            CHECK(codec.transform->GetOutputAvailableType(codec.out, i, &type));
            GUID sub;
            CHECK(type->GetGUID(MF_MT_SUBTYPE, &sub));
            if (sub != MFVideoFormat_NV12)
                continue;
            UINT w, h;
            CHECK(MFGetAttributeSize(type.Get(), MF_MT_FRAME_SIZE, &w, &h));
            if (!w || !h || (w | h) & 1 || w > 8192 || h > 8192 || UINT64(w) * h > 7680ull * 4320)
                return E_INVALIDARG;
            CHECK(codec.transform->SetOutputType(codec.out, type.Get(), 0));
            pool.clear();
            coded_w = width = w;
            coded_h = height = h;
            top = left = 0;
            for (const GUID key : {MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE}) {
                MFVideoArea area{};
                if (FAILED(type->GetBlob(key, reinterpret_cast<BYTE *>(&area), sizeof(area), nullptr)))
                    continue;
                if (area.OffsetX.value < 0 || area.OffsetY.value < 0 || area.Area.cx < 2 || area.Area.cy < 2)
                    continue;
                UINT x = area.OffsetX.value, y = area.OffsetY.value, dw = area.Area.cx, dh = area.Area.cy;
                if ((x | y | dw | dh) & 1 || x + dw > w || y + dh > h)
                    continue;
                width = dw;
                height = dh;
                left = x;
                top = y;
                break;
            }
            return S_OK;
        }
    }
    HRESULT decode(const BYTE *data, DWORD len, LONGLONG pts) {
        ComPtr<IMFMediaBuffer> buf;
        CHECK(MFCreateMemoryBuffer(len, &buf));
        BYTE *dst;
        CHECK(buf->Lock(&dst, nullptr, nullptr));
        memcpy(dst, data, len);
        CHECK(buf->Unlock());
        CHECK(buf->SetCurrentLength(len));
        ComPtr<IMFSample> input;
        CHECK(MFCreateSample(&input));
        CHECK(input->AddBuffer(buf.Get()));
        CHECK(input->SetSampleTime(pts));
        CHECK(codec.transform->ProcessInput(codec.in, input.Get(), 0));
        for (int attempt = 0; attempt < 3; ++attempt) {
            ComPtr<IMFSample> sample;
            HRESULT hr = codec.output(sample);
            if (hr == MF_E_TRANSFORM_STREAM_CHANGE || hr == MF_E_TRANSFORM_TYPE_NOT_SET) {
                CHECK(choose_format());
                continue;
            }
            if (hr == MF_E_TRANSFORM_NEED_MORE_INPUT)
                return S_FALSE;
            CHECK(hr);
            if (!sample)
                return S_FALSE;
            if (!width)
                CHECK(choose_format());
            ComPtr<IMFMediaBuffer> output;
            CHECK(sample->GetBufferByIndex(0, &output));
            CHECK(sample->GetSampleTime(&source_time));
            surface.reset();
            ComPtr<IMFDXGIBuffer> dx;
            if (SUCCEEDED(output.As(&dx))) {
                ComPtr<ID3D11Texture2D> texture;
                UINT sub = 0;
                if (SUCCEEDED(dx->GetResource(IID_PPV_ARGS(&texture))) &&
                    SUCCEEDED(dx->GetSubresourceIndex(&sub))) {
                    auto free = std::find_if(pool.begin(), pool.end(),
                                             [](const auto &item) { return item.use_count() == 1; });
                    auto next = free == pool.end() ? std::make_shared<Surface>() : *free;
                    bool cache = free == pool.end() && pool.size() < 4;
                    if (SUCCEEDED(next->copy(texture.Get(), sub, width, height, left, top))) {
                        if (cache)
                            pool.push_back(next);
                        surface = std::move(next);
                        return S_OK;
                    }
                }
            }
            DWORD needed = coded_w * coded_h * 3 / 2;
            bool crop = width != coded_w || height != coded_h;
            auto &target = crop ? padded : pixels;
            target.resize(needed);
            ComPtr<IMF2DBuffer> plane;
            if (SUCCEEDED(output.As(&plane))) {
                DWORD count;
                CHECK(plane->GetContiguousLength(&count));
                if (count != needed)
                    return MF_E_INVALIDMEDIATYPE;
                CHECK(plane->ContiguousCopyTo(target.data(), needed));
            } else {
                DWORD count;
                CHECK(output->GetCurrentLength(&count));
                if (count != needed)
                    return MF_E_INVALIDMEDIATYPE;
                BYTE *ptr;
                CHECK(output->Lock(&ptr, nullptr, nullptr));
                memcpy(target.data(), ptr, needed);
                CHECK(output->Unlock());
            }
            if (crop) {
                pixels.resize(width * height * 3 / 2);
                for (UINT y = 0; y < height; ++y)
                    memcpy(pixels.data() + y * width, padded.data() + (top + y) * coded_w + left, width);
                for (UINT y = 0; y < height / 2; ++y)
                    memcpy(pixels.data() + (height + y) * width,
                           padded.data() + (coded_h + top / 2 + y) * coded_w + left, width);
            }
            return S_OK;
        }
        return E_FAIL;
    }
};
} // namespace
extern "C" void *snow_decoder_new() {
    for (bool hardware : {true, false}) {
        reset_error();
        auto p = std::unique_ptr<Decoder>(new (std::nothrow) Decoder);
        HRESULT hr = p ? p->init(hardware) : E_OUTOFMEMORY;
        if (SUCCEEDED(hr))
            return p.release();
        error_hresult = hr;
        if (!error_line) { error_line = __LINE__; error_operation = "Decoder::init"; }
    }
    return nullptr;
}
extern "C" int snow_decoder_read(void *handle, const BYTE *data, unsigned length, long long pts, unsigned *w,
                                 unsigned *h, const BYTE **nv12, long long *output_pts, void **surface) {
    auto &dec = *static_cast<Decoder *>(handle);
    try {
        reset_error();
        HRESULT hr = dec.decode(data, length, pts);
        if (hr == S_OK) {
            *w = dec.width;
            *h = dec.height;
            *surface = dec.surface ? new std::shared_ptr<Surface>(std::move(dec.surface)) : nullptr;
            *nv12 = *surface ? nullptr : dec.pixels.data();
            *output_pts = dec.source_time;
        }
        return hr;
    } catch (const std::bad_alloc &) {
        return E_OUTOFMEMORY;
    }
}
extern "C" void snow_decoder_close(void *p) { delete static_cast<Decoder *>(p); }
extern "C" void snow_surface_close(void *p) { delete static_cast<std::shared_ptr<Surface> *>(p); }
extern "C" int snow_surface_download(void *p, int rgba, BYTE *data, unsigned size) {
    return (*static_cast<std::shared_ptr<Surface> *>(p))->download(rgba != 0, data, size);
}
extern "C" int snow_surface_gl(void *p, unsigned texture) {
    if (!wglGetCurrentContext() || !texture)
        return 0;
    auto s = static_cast<std::shared_ptr<Surface> *>(p)->get();
    auto ctx = wglGetCurrentContext();
    if (s->painted_context == ctx && s->painted_texture == texture)
        return 1;
    if (!copy_gl(s, texture)) {
        // WGL interop is optional. Cross-adapter and software GL contexts use
        // a bounded readback of the same surface.
        try {
            std::vector<BYTE> bytes(s->w * s->h * 4);
            if (FAILED(s->download(true, bytes.data(), UINT(bytes.size()))))
                return 0;
            GLint prior = 0;
            glGetIntegerv(GL_TEXTURE_BINDING_2D, &prior);
            glBindTexture(GL_TEXTURE_2D, texture);
            glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, s->w, s->h, GL_RGBA, GL_UNSIGNED_BYTE, bytes.data());
            glBindTexture(GL_TEXTURE_2D, prior);
            if (glGetError() != GL_NO_ERROR)
                return 0;
        } catch (const std::bad_alloc &) {
            return 0;
        }
    }
    s->painted_context = ctx;
    s->painted_texture = texture;
    return 1;
}
