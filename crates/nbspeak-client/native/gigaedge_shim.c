/*
 * gigaedge_shim.c — GigaEdge Enhance SDK 的 C 垫片（隔离 SDK 内存管理）。
 *
 * 必须以 /MD 编译为独立 DLL：giga-edge-enhance.dll 使用 UCRT，
 * ProcessChunkFp 返回的缓冲由调用方 free，只有共享同一 UCRT 堆时安全。
 * Rust 侧保持 +crt-static，只通过值拷贝接口交互。
 */

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "enhance/c_api.h"

#define GEE_SHIM_OK             0
#define GEE_SHIM_ERR_BAD_ARGS  -1
#define GEE_SHIM_ERR_ALLOC     -2
#define GEE_SHIM_ERR_INIT      -3
#define GEE_SHIM_ERR_PROCESS   -4
#define GEE_SHIM_ERR_OVERFLOW  -5

typedef struct GigaEdgeShimHandle {
    GigaEdgeEnhanceDenoise model;
    GigaEdgeEnhanceContext ctx;
} GigaEdgeShimHandle;

/* 创建：初始化 denoiser 并创建上下文（sample_rate 同时用于输入与输出）。 */
__declspec(dllexport) int gigaedge_shim_create(const char* config_path, uint32_t sample_rate,
                                               GigaEdgeShimHandle** out)
{
    if (config_path == NULL || out == NULL) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    *out = NULL;

    GigaEdgeShimHandle* handle = (GigaEdgeShimHandle*)malloc(sizeof(GigaEdgeShimHandle));
    if (handle == NULL) {
        return GEE_SHIM_ERR_ALLOC;
    }
    handle->model = NULL;
    handle->ctx = NULL;

    GigaEdgeEnhanceRetCode rc = GigaEdgeEnhanceDenoiseInit(config_path, &handle->model);
    if (rc != SUCCESS) {
        free(handle);
        return GEE_SHIM_ERR_INIT;
    }

    rc = GigaEdgeEnhanceDenoiseCreateContext(handle->model, &handle->ctx, sample_rate, sample_rate);
    if (rc != SUCCESS) {
        GigaEdgeEnhanceDenoiseFree(&handle->model);
        free(handle);
        return GEE_SHIM_ERR_INIT;
    }

    *out = handle;
    return GEE_SHIM_OK;
}

/* 处理：调用 ProcessChunkFp，释放 SDK 内存并把结果拷贝到调用方缓冲区。
 * 返回 GEE_SHIM_OK 时 *output_samples 为实际输出采样数（0 = 模型累积中，合法）。 */
__declspec(dllexport) int gigaedge_shim_process(GigaEdgeShimHandle* handle, const float* input,
                                                uint64_t input_samples, float* output,
                                                uint64_t output_capacity_samples,
                                                uint64_t* output_samples)
{
    if (handle == NULL || handle->model == NULL || handle->ctx == NULL || input == NULL ||
        output == NULL || output_samples == NULL) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    if (input_samples > SIZE_MAX / sizeof(float) || output_capacity_samples > SIZE_MAX / sizeof(float)) {
        return GEE_SHIM_ERR_BAD_ARGS;
    }
    *output_samples = 0;

    uint8_t* sdk_out = NULL;
    uint64_t sdk_out_bytes = 0;
    GigaEdgeEnhanceRetCode rc = GigaEdgeEnhanceDenoiseProcessChunkFp(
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

/* 销毁：先上下文后 denoiser，尾音数据随上下文丢弃。 */
__declspec(dllexport) void gigaedge_shim_destroy(GigaEdgeShimHandle** handle)
{
    if (handle == NULL || *handle == NULL) {
        return;
    }
    GigaEdgeShimHandle* h = *handle;
    if (h->model != NULL && h->ctx != NULL) {
        GigaEdgeEnhanceDenoiseDestroyContext(h->model, &h->ctx);
        h->ctx = NULL;
    }
    if (h->model != NULL) {
        GigaEdgeEnhanceDenoiseFree(&h->model);
    }
    free(h);
    *handle = NULL;
}
