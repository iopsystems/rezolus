// Time each NVML call of a rezolus gpu_nvidia refresh (origin/main, nvml-wrapper
// 0.12.1) separately, in the sampler's order, and the whole sweep with one
// timer. Build on the host:  gcc -O2 -Wall -o nvml_calls nvml_calls.c -ldl
//
// Usage: nvml_calls SETTLE_S PART:ROUNDS:SPACING_MS [PART:ROUNDS:SPACING_MS ...]
//   After nvmlInit_v2 it reads the pstate once a second for SETTLE_S seconds
//   (line "S"), then runs each part: ROUNDS sweeps whose starts are SPACING_MS
//   apart (the next sweep starts at once when one overruns). One line per round:
//     R part round t_ms pstate sweep_us c1_us c2_us ...
//   t_ms is the sweep's start, counted from nvmlInit_v2's return; pstate is read
//   just before the sweep, outside its timer. A line "RC" per part gives each
//   call's return code in that part's first round, and "ERR" counts nonzero
//   return codes per call at the end of the part.
// Only the first GPU (index 0) is timed: the task is about one L4.
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef int ret_t;
typedef void *dev_t_;

static void *lib;
static void *sym(const char *name) {
    void *p = dlsym(lib, name);
    if (!p) printf("NOSYM %s\n", name);
    return p;
}

static double now_us(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e6 + t.tv_nsec / 1e3;
}

static void sleep_until(double t_us) {
    double d = t_us - now_us();
    if (d <= 0) return;
    struct timespec ts = {(time_t)(d / 1e6), (long)((d - (time_t)(d / 1e6) * 1e6) * 1e3)};
    nanosleep(&ts, NULL);
}

// The calls, in refresh_nvml's order (src/agent/samplers/gpu/linux/nvidia/mod.rs).
enum {
    C_HANDLE, C_ENERGY, C_POWER, C_TEMP, C_PCIE_RX, C_PCIE_TX, C_LINK_WIDTH, C_LINK_GEN,
    C_MEMORY, C_CLK_GR, C_CLK_SM, C_CLK_MEM, C_CLK_VIDEO, C_UTIL, C_ENC_UTIL, C_DEC_UTIL,
    C_JPG_UTIL, C_OFA_UTIL, C_ENC_STATS, C_GPM_SAMPLE, NCALLS
};
static const char *names[NCALLS] = {
    "handle_by_index_v2", "total_energy", "power_usage", "temperature_gpu", "pcie_throughput_rx",
    "pcie_throughput_tx", "curr_pcie_link_width", "curr_pcie_link_gen", "memory_info_v2",
    "clock_graphics", "clock_sm", "clock_mem", "clock_video", "utilization_rates",
    "encoder_utilization", "decoder_utilization", "jpg_utilization", "ofa_utilization",
    "encoder_stats", "gpm_sample_alloc_get_free"};

typedef struct { unsigned version; unsigned long long total, reserved, free, used; } mem_v2_t;
typedef struct { unsigned gpu, memory; } util_t;
typedef struct { unsigned version; unsigned isSupportedDevice; } gpm_support_t;

static ret_t (*fInit)(void);
static ret_t (*fHandle)(unsigned, dev_t_ *);
static ret_t (*fEnergy)(dev_t_, unsigned long long *);
static ret_t (*fPower)(dev_t_, unsigned *);
static ret_t (*fTemp)(dev_t_, int, unsigned *);
static ret_t (*fPcie)(dev_t_, int, unsigned *);
static ret_t (*fLinkW)(dev_t_, unsigned *);
static ret_t (*fLinkG)(dev_t_, unsigned *);
static ret_t (*fMem)(dev_t_, mem_v2_t *);
static ret_t (*fClock)(dev_t_, int, unsigned *);
static ret_t (*fUtil)(dev_t_, util_t *);
static ret_t (*fEncU)(dev_t_, unsigned *, unsigned *);
static ret_t (*fDecU)(dev_t_, unsigned *, unsigned *);
static ret_t (*fJpgU)(dev_t_, unsigned *, unsigned *);
static ret_t (*fOfaU)(dev_t_, unsigned *, unsigned *);
static ret_t (*fEncS)(dev_t_, unsigned *, unsigned *, unsigned *);
static ret_t (*fPstate)(dev_t_, int *);
static ret_t (*fGpmSupport)(dev_t_, gpm_support_t *);
static ret_t (*fGpmAlloc)(void **);
static ret_t (*fGpmGet)(dev_t_, void *);
static ret_t (*fGpmFree)(void *);

static int gpm_supported;

// One sweep; per-call times into us[], return codes into rc[]. Returns the
// sweep's own time (one timer around everything).
static double sweep(double *us, int *rc) {
    dev_t_ d = 0;
    unsigned a, b, c;
    unsigned long long e;
    mem_v2_t m;
    util_t u;
    double t0, t, sweep0 = now_us();
#define TIME(id, expr) do { t0 = now_us(); rc[id] = (expr); t = now_us(); us[id] = t - t0; } while (0)
    TIME(C_HANDLE, fHandle(0, &d));
    TIME(C_ENERGY, fEnergy(d, &e));
    TIME(C_POWER, fPower(d, &a));
    TIME(C_TEMP, fTemp(d, 0, &a));          // NVML_TEMPERATURE_GPU
    TIME(C_PCIE_RX, fPcie(d, 1, &a));        // NVML_PCIE_UTIL_RX_BYTES
    TIME(C_PCIE_TX, fPcie(d, 0, &a));        // NVML_PCIE_UTIL_TX_BYTES
    TIME(C_LINK_WIDTH, fLinkW(d, &a));
    TIME(C_LINK_GEN, fLinkG(d, &a));         // the sampler calls it only when width succeeded
    memset(&m, 0, sizeof m);
    m.version = (unsigned)(sizeof(mem_v2_t) | (2u << 24));
    TIME(C_MEMORY, fMem(d, &m));
    TIME(C_CLK_GR, fClock(d, 0, &a));        // NVML_CLOCK_GRAPHICS
    TIME(C_CLK_SM, fClock(d, 1, &a));        // NVML_CLOCK_SM
    TIME(C_CLK_MEM, fClock(d, 2, &a));       // NVML_CLOCK_MEM
    TIME(C_CLK_VIDEO, fClock(d, 3, &a));     // NVML_CLOCK_VIDEO
    TIME(C_UTIL, fUtil(d, &u));
    TIME(C_ENC_UTIL, fEncU ? fEncU(d, &a, &b) : -1);
    TIME(C_DEC_UTIL, fDecU ? fDecU(d, &a, &b) : -1);
    TIME(C_JPG_UTIL, fJpgU ? fJpgU(d, &a, &b) : -1);
    TIME(C_OFA_UTIL, fOfaU ? fOfaU(d, &a, &b) : -1);
    TIME(C_ENC_STATS, fEncS ? fEncS(d, &a, &b, &c) : -1);
    if (gpm_supported) {
        // nvml-wrapper's gpm_sample(): alloc + nvmlGpmSampleGet; the sample is
        // freed when the previous one is dropped. gpm_metrics_get is not timed.
        void *s = 0;
        t0 = now_us();
        rc[C_GPM_SAMPLE] = fGpmAlloc(&s);
        if (!rc[C_GPM_SAMPLE]) { rc[C_GPM_SAMPLE] = fGpmGet(d, s); fGpmFree(s); }
        us[C_GPM_SAMPLE] = now_us() - t0;
    } else {
        rc[C_GPM_SAMPLE] = -2; us[C_GPM_SAMPLE] = 0;
    }
#undef TIME
    return now_us() - sweep0;
}

int main(int argc, char **argv) {
    if (argc < 3) { fprintf(stderr, "usage: %s SETTLE_S PART:ROUNDS:SPACING_MS...\n", argv[0]); return 2; }
    lib = dlopen("libnvidia-ml.so.1", RTLD_NOW);
    if (!lib) { fprintf(stderr, "%s\n", dlerror()); return 1; }
    fInit = sym("nvmlInit_v2");
    fHandle = sym("nvmlDeviceGetHandleByIndex_v2");
    fEnergy = sym("nvmlDeviceGetTotalEnergyConsumption");
    fPower = sym("nvmlDeviceGetPowerUsage");
    fTemp = sym("nvmlDeviceGetTemperature");
    fPcie = sym("nvmlDeviceGetPcieThroughput");
    fLinkW = sym("nvmlDeviceGetCurrPcieLinkWidth");
    fLinkG = sym("nvmlDeviceGetCurrPcieLinkGeneration");
    fMem = sym("nvmlDeviceGetMemoryInfo_v2");
    fClock = sym("nvmlDeviceGetClockInfo");
    fUtil = sym("nvmlDeviceGetUtilizationRates");
    fEncU = sym("nvmlDeviceGetEncoderUtilization");
    fDecU = sym("nvmlDeviceGetDecoderUtilization");
    fJpgU = sym("nvmlDeviceGetJpgUtilization");
    fOfaU = sym("nvmlDeviceGetOfaUtilization");
    fEncS = sym("nvmlDeviceGetEncoderStats");
    fPstate = sym("nvmlDeviceGetPerformanceState");
    fGpmSupport = sym("nvmlGpmQueryDeviceSupport");
    fGpmAlloc = sym("nvmlGpmSampleAlloc");
    fGpmGet = sym("nvmlGpmSampleGet");
    fGpmFree = sym("nvmlGpmSampleFree");
    if (!fInit || !fHandle || !fEnergy || !fPower || !fTemp || !fPcie || !fLinkW || !fLinkG ||
        !fMem || !fClock || !fUtil || !fPstate)
        return 1;
    double ti0 = now_us();
    ret_t r = fInit();
    double tinit = now_us();
    printf("INIT rc=%d init_us=%.1f\n", r, tinit - ti0);
    if (r) return 1;
    dev_t_ d;
    r = fHandle(0, &d);
    if (r) { printf("HANDLE rc=%d\n", r); return 1; }
    if (fGpmSupport) {
        gpm_support_t g = {1, 0};   // NVML_GPM_SUPPORT_VERSION
        r = fGpmSupport(d, &g);
        gpm_supported = !r && g.isSupportedDevice && fGpmAlloc && fGpmGet && fGpmFree;
        printf("GPM rc=%d supported=%u\n", r, g.isSupportedDevice);
    }
    printf("CALLS");
    for (int i = 0; i < NCALLS; i++) printf(" %s", names[i]);
    printf("\n");
    fflush(stdout);

    int settle = atoi(argv[1]);
    for (int s = 0; s < settle; s++) {
        sleep_until(tinit + s * 1e6);
        int p = -1;
        fPstate(d, &p);
        printf("S t_ms=%.0f pstate=P%d\n", (now_us() - tinit) / 1e3, p);
        fflush(stdout);
    }
    sleep_until(tinit + settle * 1e6);

    for (int a = 2; a < argc; a++) {
        char part[64];
        int rounds = 0, spacing = 0;
        if (sscanf(argv[a], "%63[^:]:%d:%d", part, &rounds, &spacing) != 3) {
            fprintf(stderr, "bad part %s\n", argv[a]); return 2;
        }
        printf("PART %s rounds=%d spacing_ms=%d\n", part, rounds, spacing);
        int errs[NCALLS] = {0};
        double next = now_us();
        for (int k = 0; k < rounds; k++) {
            sleep_until(next);
            double start = now_us();
            next = start + spacing * 1e3;
            int p = -1;
            fPstate(d, &p);
            double us[NCALLS], tot;
            int rc[NCALLS];
            double ts = now_us();
            tot = sweep(us, rc);
            if (k == 0) {
                printf("RC %s", part);
                for (int i = 0; i < NCALLS; i++) printf(" %d", rc[i]);
                printf("\n");
            }
            for (int i = 0; i < NCALLS; i++) if (rc[i] > 0) errs[i]++;
            printf("R %s %d %.1f P%d %.1f", part, k, (ts - tinit) / 1e3, p, tot);
            for (int i = 0; i < NCALLS; i++) printf(" %.1f", us[i]);
            printf("\n");
            fflush(stdout);
        }
        printf("ERR %s", part);
        for (int i = 0; i < NCALLS; i++) printf(" %d", errs[i]);
        printf("\n");
    }
    return 0;
}
