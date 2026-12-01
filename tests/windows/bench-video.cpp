#include "../../src/bin/snowrc/video_mf.cpp"
#include <cstdio>
#include <cstdlib>
#include <chrono>
#include <thread>
#include <atomic>
#include <deque>
#include <mutex>
#include <condition_variable>
using Clock = std::chrono::steady_clock;
int main(int argc, char **argv) {
    timeBeginPeriod(1);
    UINT width = argc > 1 ? atoi(argv[1]) : 1920, height = argc > 2 ? atoi(argv[2]) : 1080;
    UINT fps = 120, frames = argc > 3 ? atoi(argv[3]) : 72000;
    if (width < 128 || height < 64 || width > 4096 || height > 2160 || (width | height) % 2 || frames < 3 ||
        frames > 120 * 3600) {
        fprintf(stderr,
                "Usage: bench-video [even width 128..4096] [even height 64..2160] [frames 3..432000]\n");
        return 1;
    }
    WNDCLASSW wc{};
    wc.style = CS_OWNDC;
    wc.lpfnWndProc = DefWindowProcW;
    wc.lpszClassName = L"SnowRCVideoQualification";
    RegisterClassW(&wc);
    HWND wnd = CreateWindowW(wc.lpszClassName, L"", WS_POPUP, 0, 0, 16, 16, nullptr, nullptr,
                             GetModuleHandleW(nullptr), nullptr);
    HDC dc = GetDC(wnd);
    PIXELFORMATDESCRIPTOR pf{sizeof(pf), 1};
    pf.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
    pf.iPixelType = PFD_TYPE_RGBA;
    pf.cColorBits = 32;
    auto n = ChoosePixelFormat(dc, &pf);
    SetPixelFormat(dc, n, &pf);
    HGLRC ctx = wglCreateContext(dc);
    if (!ctx || !wglMakeCurrent(dc, ctx))
        return 2;
    GLuint tex = 0;
    glGenTextures(1, &tex);
    glBindTexture(GL_TEXTURE_2D, tex);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, width, height, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
    Decoder dec;
    auto hr = dec.init(true);
    if (FAILED(hr)) {
        printf("decode init %lx\n", hr);
        return 3;
    }
    std::vector<BYTE> raw(width * height * 3);
    // Red top half, blue bottom half, changing grayscale tile encodes the source sequence.
    for (UINT y = 0; y < height; y++)
        for (UINT x = 0; x < width; x++)
            raw[(y * width + x) * 3 + (y < height / 2 ? 0 : 2)] = 240;
    std::vector<BYTE> gl_pixels(width * height * 4);
    UINT received = 0, interop = 0, verified = 0;
    std::vector<double> gaps, latencies;
    struct Unit {
        std::vector<BYTE> data;
        LONGLONG pts;
    };
    std::mutex mutex;
    std::condition_variable cv;
    std::deque<Unit> queue;
    bool done = false;
    std::atomic_bool cancel{false};
    HRESULT source_hr = S_OK;
    Clock::time_point begin, previous;
    LONGLONG last_pts = -1;
    std::thread producer([&] {
        Encoder enc;
        source_hr = enc.init(width, height, fps, 20000000, true);
        begin = previous = Clock::now();
        for (UINT i = 0; SUCCEEDED(source_hr) && i < frames && !cancel; ++i) {
            std::this_thread::sleep_until(begin + std::chrono::microseconds(i * 1000000ull / fps));
            BYTE value = BYTE(32 + 3 * (i % 64));
            for (UINT y = 0; y < 48; y++)
                memset(&raw[y * width * 3], value, 48 * 3);
            LONGLONG pts = 0;
            source_hr = enc.tick(10000000 + i * 10000000ull / fps, i == 0, 0, &pts, raw.data());
            if (FAILED(source_hr))
                printf("encoder failed at %u HR %lx native line %d\n", i, source_hr, error_line);
            if (source_hr == S_OK) {
                std::lock_guard<std::mutex> lock(mutex);
                queue.push_back({enc.bytes, pts});
                if (queue.size() > 120) {
                    printf("consumer over one second behind at %u\n", i);
                    source_hr = E_FAIL;
                }
                cv.notify_one();
            }
        }
        std::lock_guard<std::mutex> lock(mutex);
        done = true;
        cv.notify_one();
    });
    struct Join {
        std::thread &thread;
        std::atomic_bool &cancel;
        ~Join() {
            cancel = true;
            thread.join();
        }
    } guard{producer, cancel};
    for (;;) {
        Unit unit;
        {
            std::unique_lock<std::mutex> lock(mutex);
            cv.wait(lock, [&] { return done || !queue.empty(); });
            if (queue.empty())
                break;
            unit = std::move(queue.front());
            queue.pop_front();
        }
        auto pts = unit.pts;
        hr = dec.decode(unit.data.data(), UINT(unit.data.size()), pts);
        if (FAILED(hr)) {
            printf("decode %lx at %d\n", hr, error_line);
            return 6;
        }
        if (hr != S_OK)
            continue;
        if (dec.width != width || dec.height != height || dec.source_time <= last_pts)
            return 7;
        last_pts = dec.source_time;
        if (dec.surface) {
            if (copy_gl(dec.surface.get(), tex))
                interop++;
            else if (!snow_surface_gl(&dec.surface, tex))
                return 8;
            if (received % 60 == 0) {
                glGetTexImage(GL_TEXTURE_2D, 0, GL_RGBA, GL_UNSIGNED_BYTE, gl_pixels.data());
                auto top = &gl_pixels[(width / 2) * 4],
                     bottom = &gl_pixels[((height - 1) * width + width / 2) * 4];
                if (top[0] < 175 || top[2] > 80 || bottom[2] < 175 || bottom[0] > 80) {
                    printf("orientation/color mismatch: top %d,%d,%d bottom %d,%d,%d\n", top[0], top[1],
                           top[2], bottom[0], bottom[1], bottom[2]);
                    return 9;
                }
                auto seq = (dec.source_time - 10000000) * fps / 10000000.0;
                int expected = 32 + 3 * (int(seq + 0.5) % 64);
                if (std::abs(int(gl_pixels[(width * 16 + 16) * 4]) - expected) > 12) {
                    printf("source sequence mismatch\n");
                    return 10;
                }
                verified++;
            }
        } else {
            fprintf(stderr, "GPU presentation unavailable on this device\n");
            return 8;
        }
        glFinish();
        auto now = Clock::now();
        if (received)
            gaps.push_back(std::chrono::duration<double, std::milli>(now - previous).count());
        latencies.push_back(std::chrono::duration<double, std::milli>(now - begin).count() -
                            (last_pts - 10000000) / 10000.);
        previous = now;
        received++;
    }
    if (received < 2 || FAILED(source_hr)) {
        printf("native qualification failed HRESULT %lx after %u presented\n", source_hr, received);
        return 11;
    }
    std::sort(gaps.begin(), gaps.end());
    std::sort(latencies.begin(), latencies.end());
    auto sec = std::chrono::duration<double>(Clock::now() - begin).count();
    printf("%ux%u target 120 generated %u decoded %u elapsed %.3f fps %.2f interop %u image_checks %u "
           "gap_p99 %.2f ms local_pipeline_p95 %.2f ms\n",
           width, height, frames, received, sec, received / sec, interop, verified,
           gaps[gaps.size() * 99 / 100], latencies[latencies.size() * 95 / 100]);
    glDeleteTextures(1, &tex);
    wglMakeCurrent(nullptr, nullptr);
    wglDeleteContext(ctx);
    ReleaseDC(wnd, dc);
    DestroyWindow(wnd);
    timeEndPeriod(1);
    return 0;
}
