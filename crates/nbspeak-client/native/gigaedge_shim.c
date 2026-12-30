/*
 * gigaedge_shim.c — GigaEdge Enhance SDK 的 C 垫片（隔离 SDK 内存管理，并动态加载 ONNX/TFLite 后端）。
 *
 * 以 /MD 编译为独立 DLL；giga-edge-enhance.dll 默认使用 UCRT，
 * ProcessChunkFp 返回的缓冲由调用方 free，只有共享同一 UCRT 时才安全。
 * Rust 侧保持 +crt-static，只通过值接口交互。
 */

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "enhance/c_api.h"

#define GEE_SHIM_OK             0
#define GEE_SHIM_ERR_BAD_ARGS  -1
#define GEE_SHIM_ERR_ALLOC     -2
#define GEE_SHIM_ERR_INIT      -3
#define GEE_SHIM_ERR_PROCESS   -4
#define GEE_SHIM_ERR_OVERFLOW  -5

typedef GigaEdgeEnhanceRetCode (*GeeInitFn)(const char*, GigaEdgeEnhanceDenoise*);
typedef void (*GeeFreeFn)(GigaEdgeEnhanceDenoise*);
typedef GigaEdgeEnhanceRetCode (*GeeCreateContextFn)(GigaEdgeEnhanceDenoise, GigaEdgeEnhanceContext*,
                                                     uint32_t, uint32_t);
typedef void (*GeeDestroyContextFn)(GigaEdgeEnhanceDenoise, GigaEdgeEnhanceContext*);
typedef GigaEdgeEnhanceRetCode (*GeeProcessFpFn)(GigaEdgeEnhanceDenoise, GigaEdgeEnhanceContext,
                                                 const uint8_t*, uint64_t, uint8_t**, uint64_t*);

typedef struct GigaEdgeShimHandle {
    HMODULE module;
    GigaEdgeEnhanceDenoise model;
    GigaEdgeEnhanceContext ctx;
    GeeFreeFn free_model;
    GeeDestroyContextFn destroy_context;
    GeeProcessFpFn process_fp;
} GigaEdgeShimHandle;

static void teardown(GigaEdgeShimHandle* handle)
{
    if (handle == NULL) {
        return;
    }
    if (handle->model != NULL && handle->ctx != NULL && handle->destroy_context != NULL) {
        handle->destroy_context(handle->model, &handle->ctx);
        handle->ctx = NULL;
    }
    if (handle->model != NULL && handle->free_model != NULL) {
        handle->free_model(&handle->model);
    }
    if (handle->module != NULL) {
        FreeLibrary(handle->module);
        handle->module = NULL;
    }
}

/* 从指定后端目录（gigaedge/onnx 或 gigaedge/tflite）加载对应 SDK DLL 并初始化 denoiser。 */
__declspec(dllexport) int gigaedge_shim_create(const char* backend_dir, const char* config_path,
                                               uint32_t sample_rate, GigaEdgeShimHandle** out)
{
    if (backend_dir == NULL || config_path == NULL || out == NULL) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    *out = NULL;

    char dll_path[4096];
    int written = snprintf(dll_path, sizeof(dll_path), "%s\\giga-edge-enhance.dll", backend_dir);
    if (written <= 0 || (size_t)written >= sizeof(dll_path)) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }

    HMODULE module = LoadLibraryExA(dll_path, NULL, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (module == NULL) {
        return GEE_SHIM_ERR_INIT;
    }

    GeeInitFn init_fn = (GeeInitFn)GetProcAddress(module, "GigaEdgeEnhanceDenoiseInit");
    GeeFreeFn free_fn = (GeeFreeFn)GetProcAddress(module, "GigaEdgeEnhanceDenoiseFree");
    GeeCreateContextFn create_ctx_fn =
        (GeeCreateContextFn)GetProcAddress(module, "GigaEdgeEnhanceDenoiseCreateContext");
    GeeDestroyContextFn destroy_ctx_fn =
        (GeeDestroyContextFn)GetProcAddress(module, "GigaEdgeEnhanceDenoiseDestroyContext");
    GeeProcessFpFn process_fn =
        (GeeProcessFpFn)GetProcAddress(module, "GigaEdgeEnhanceDenoiseProcessChunkFp");
    if (init_fn == NULL || free_fn == NULL || create_ctx_fn == NULL || destroy_ctx_fn == NULL ||
        process_fn == NULL) {
        FreeLibrary(module);
        return GEE_SHIM_ERR_INIT;
    }

    GigaEdgeShimHandle* handle = (GigaEdgeShimHandle*)calloc(1, sizeof(GigaEdgeShimHandle));
    if (handle == NULL) {
        FreeLibrary(module);
        return GEE_SHIM_ERR_ALLOC;
    }
    handle->module = module;
    handle->free_model = free_fn;
    handle->destroy_context = destroy_ctx_fn;
    handle->process_fp = process_fn;

    GigaEdgeEnhanceRetCode rc = init_fn(config_path, &handle->model);
    if (rc != SUCCESS) {
        teardown(handle);
        free(handle);
        return GEE_SHIM_ERR_INIT;
    }

    rc = create_ctx_fn(handle->model, &handle->ctx, sample_rate, sample_rate);
    if (rc != SUCCESS) {
        teardown(handle);
        free(handle);
        return GEE_SHIM_ERR_INIT;
    }

    *out = handle;
    return GEE_SHIM_OK;
}

/* 调用 ProcessChunkFp 并释放 SDK 内存，把结果拷贝到调用方缓冲。
 * 返回 GEE_SHIM_OK 时 *output_samples 为实际输出采样数（0 = 模型累积中，合法）。 */
__declspec(dllexport) int gigaedge_shim_process(GigaEdgeShimHandle* handle, const float* input,
                                                uint64_t input_samples, float* output,
                                                uint64_t output_capacity_samples,
                                                uint64_t* output_samples)
{
    if (handle == NULL || handle->model == NULL || handle->ctx == NULL || handle->process_fp == NULL ||
        input == NULL || output == NULL || output_samples == NULL) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    if (input_samples > SIZE_MAX / sizeof(float) || output_capacity_samples > SIZE_MAX / sizeof(float)) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    *output_samples = 0;

    uint8_t* sdk_out = NULL;
    uint64_t sdk_out_bytes = 0;
    GigaEdgeEnhanceRetCode rc = handle->process_fp(
        handle->model, handle->ctx, (const uint8_t*)input, input_samples * (uint64_t)sizeof(float),
        &sdk_out, &sdk_out_bytes);

    if (rc != SUCCESS) {
        if (sdk_out != NULL) {
            free(sdk_out);
            sdk_out = NULL;
        }
        if (rc == CONTEXT_ACCUMULATION || rc == RESAMPLING_INPUT_BUFFER_ACCUMULATION ||
            rc == RESAMPLING_OUTPUT_BUFFER_ACCUMULATION) {
            return GEE_SHIM_OK;
        }
        return GEE_SHIM_ERR_PROCESS;
    }

    uint64_t out_samples = (sdk_out == NULL) ? 0 : sdk_out_bytes / (uint64_t)sizeof(float);
    if (out_samples > output_capacity_samples) {
        if (sdk_out != NULL) {
            free(sdk_out);
            sdk_out = NULL;
        }
        return GEE_SHIM_ERR_OVERFLOW;
    }
    if (out_samples > 0) {
        memcpy(output, sdk_out, (size_t)out_samples * sizeof(float));
    }
    *output_samples = out_samples;

    if (sdk_out != NULL) {
        free(sdk_out);
        sdk_out = NULL;
    }
    return GEE_SHIM_OK;
}

/* 销毁上下文、模型与后端 DLL 句柄。 */
__declspec(dllexport) void gigaedge_shim_destroy(GigaEdgeShimHandle** handle)
{
    if (handle == NULL || *handle == NULL) {
        return;
    }
    teardown(*handle);
    free(*handle);
    *handle = NULL;
}
