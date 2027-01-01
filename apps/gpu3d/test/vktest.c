/* vktest.exe: is Mesa's Intel Vulkan driver alive? Prints what the chip offers, adds
 * numbers up in a compute shader, draws into a picture, and checks the results. With
 * LZ_GPU=stub nothing runs, so the results are not checked, only that every step is
 * accepted. Built for Linux too, to compare the commands of both builds (compare.sh).
 *     vktest [info|compute|draw [times [pause ms]]|window [seconds]] [stub] [trace]
 * (default: info, compute, draw once).
 * "window" shows the drawing in a window and counts the pictures. With the stand-in the
 * window is orange: the stand-in paints it, to show that pictures reach the screen. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#define VK_USE_PLATFORM_WIN32_KHR
#include <windows.h>
#define OPEN(n) (void *)LoadLibraryA(n)
#define SYM(h, n) (void *)GetProcAddress((HMODULE)(h), n)
#define DRIVER "vulkan-1.dll"
#define GIPA "vkGetInstanceProcAddr"
static double now(void) { LARGE_INTEGER c, f; QueryPerformanceCounter(&c); QueryPerformanceFrequency(&f); return c.QuadPart * 1e3 / f.QuadPart; }
#else
#include <dlfcn.h>
#include <time.h>
#define OPEN(n) dlopen(n, RTLD_NOW)
#define SYM(h, n) dlsym(h, n)
#define DRIVER "libvulkan_intel.so"
#define GIPA "vk_icdGetInstanceProcAddr"
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
#endif
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "add.comp.h"
#include "tri.vert.h"
#include "tri.frag.h"

#define FNS(X) X(CreateInstance) X(EnumerateInstanceVersion) X(EnumerateInstanceExtensionProperties)
#define IFNS(X) X(EnumeratePhysicalDevices) X(GetPhysicalDeviceProperties) X(GetPhysicalDeviceMemoryProperties) \
    X(GetPhysicalDeviceQueueFamilyProperties) X(EnumerateDeviceExtensionProperties) X(CreateDevice) X(GetDeviceQueue) \
    X(CreateBuffer) X(GetBufferMemoryRequirements) X(AllocateMemory) X(BindBufferMemory) X(MapMemory) X(UnmapMemory) \
    X(CreateImage) X(GetImageMemoryRequirements) X(BindImageMemory) X(CreateImageView) X(CreateSampler) X(CreateShaderModule) \
    X(CreateDescriptorSetLayout) X(CreatePipelineLayout) X(CreateComputePipelines) X(CreateGraphicsPipelines) \
    X(CreateDescriptorPool) X(AllocateDescriptorSets) X(UpdateDescriptorSets) X(CreateCommandPool) \
    X(AllocateCommandBuffers) X(BeginCommandBuffer) X(EndCommandBuffer) X(ResetCommandBuffer) X(CmdBindPipeline) \
    X(CmdBindDescriptorSets) X(CmdPushConstants) X(CmdDispatch) X(CmdPipelineBarrier) X(CmdDraw) X(CmdClearColorImage) \
    X(CmdBeginRendering) X(CmdEndRendering) X(CmdSetViewport) X(CmdSetScissor) X(CmdCopyImageToBuffer) \
    X(QueueSubmit) X(CreateFence) X(ResetFences) X(WaitForFences) X(DeviceWaitIdle) X(DestroyDevice) X(DestroyInstance) \
    X(GetDeviceProcAddr)
#define D(n) static PFN_vk##n n;
FNS(D) IFNS(D)
#undef D

static PFN_vkGetInstanceProcAddr gipa;
static VkInstance inst;
static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkCommandBuffer cb;
static VkFence fence;
static VkPhysicalDeviceMemoryProperties mem;
static int stub, bad;

#define CHECK(x) do { VkResult r_ = (x); if (r_ != VK_SUCCESS) { printf("FAILED %s: %d (line %d)\n", #x, r_, __LINE__); exit(1); } } while (0)
#define S(T, ...) &(T){ .sType = __VA_ARGS__ }

static VkDeviceMemory alloc(VkMemoryRequirements r, VkMemoryPropertyFlags want) {
    VkDeviceMemory m;
    uint32_t t = 0;
    while (t < mem.memoryTypeCount && !((r.memoryTypeBits >> t & 1) && (mem.memoryTypes[t].propertyFlags & want) == want)) t++;
    CHECK(AllocateMemory(dev, S(VkMemoryAllocateInfo, VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = r.size, .memoryTypeIndex = t), NULL, &m));
    return m;
}
static VkBuffer buffer(VkDeviceSize size, VkBufferUsageFlags usage, void **map) {
    VkBuffer b;
    VkMemoryRequirements r;
    CHECK(CreateBuffer(dev, S(VkBufferCreateInfo, VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage), NULL, &b));
    GetBufferMemoryRequirements(dev, b, &r);
    VkDeviceMemory m = alloc(r, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT | VK_MEMORY_PROPERTY_HOST_CACHED_BIT);
    CHECK(BindBufferMemory(dev, b, m, 0));
    CHECK(MapMemory(dev, m, 0, size, 0, map));
    return b;
}
static VkShaderModule module(const uint32_t *code, size_t size) {
    VkShaderModule m;
    CHECK(CreateShaderModule(dev, S(VkShaderModuleCreateInfo, VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = code), NULL, &m));
    return m;
}
static void begin(void) {
    CHECK(BeginCommandBuffer(cb, S(VkCommandBufferBeginInfo, VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO, .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT)));
}
static double run(void) {
    CHECK(EndCommandBuffer(cb));
    double t = now();
    CHECK(QueueSubmit(queue, 1, S(VkSubmitInfo, VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cb), fence));
    CHECK(WaitForFences(dev, 1, &fence, VK_TRUE, 5000000000ull));
    t = now() - t;
    CHECK(ResetFences(dev, 1, &fence));
    CHECK(ResetCommandBuffer(cb, 0));
    return t;
}
static void compare(const char *what, uint64_t wrong, uint64_t of) {
    if (stub) printf("%s: every step accepted (no chip, so nothing to check)\n", what);
    else printf("%s: %s, %llu of %llu wrong\n", what, wrong ? "FAILED" : "OK", (unsigned long long)wrong, (unsigned long long)of);
    if (wrong && !stub) bad = 1;
}

static void info(void) {
    uint32_t n = 0, v = 0;
    VkPhysicalDeviceProperties p;
    GetPhysicalDeviceProperties(phys, &p);
    EnumerateInstanceVersion(&v);
    printf("chip: %s (%04x:%04x), Vulkan %u.%u.%u\n", p.deviceName, p.vendorID, p.deviceID,
           VK_VERSION_MAJOR(p.apiVersion), VK_VERSION_MINOR(p.apiVersion), VK_VERSION_PATCH(p.apiVersion));
    for (uint32_t i = 0; i < mem.memoryHeapCount; i++) printf("heap %u: %llu MiB\n", i, (unsigned long long)mem.memoryHeaps[i].size >> 20);
    for (uint32_t i = 0; i < mem.memoryTypeCount; i++) printf("memory type %u: heap %u, flags %x\n", i, mem.memoryTypes[i].heapIndex, mem.memoryTypes[i].propertyFlags);
    CHECK(EnumerateDeviceExtensionProperties(phys, NULL, &n, NULL));
    VkExtensionProperties *e = calloc(n, sizeof *e);
    CHECK(EnumerateDeviceExtensionProperties(phys, NULL, &n, e));
    printf("%u device extensions", n);
    if (getenv("VKTEST_LIST")) for (uint32_t i = 0; i < n; i++) printf("\n  %s", e[i].extensionName);
    printf("\n");
    free(e);
}

static VkDescriptorSetLayout set_layout;
static VkPipelineLayout layout;
static VkDescriptorSet set;
static void setup_sets(void) {
    VkDescriptorPool dp;
    VkDescriptorSetLayoutBinding b[2] = {
        { 0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL },
        { 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL } };
    VkDescriptorPoolSize ps[2] = { { b[0].descriptorType, 1 }, { b[1].descriptorType, 1 } };
    CHECK(CreateDescriptorSetLayout(dev, S(VkDescriptorSetLayoutCreateInfo, VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 2, .pBindings = b), NULL, &set_layout));
    CHECK(CreatePipelineLayout(dev, S(VkPipelineLayoutCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &set_layout,
        .pushConstantRangeCount = 1, .pPushConstantRanges = &(VkPushConstantRange){ VK_SHADER_STAGE_COMPUTE_BIT, 0, 4 }), NULL, &layout));
    CHECK(CreateDescriptorPool(dev, S(VkDescriptorPoolCreateInfo, VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1, .poolSizeCount = 2, .pPoolSizes = ps), NULL, &dp));
    CHECK(AllocateDescriptorSets(dev, S(VkDescriptorSetAllocateInfo, VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, .descriptorPool = dp, .descriptorSetCount = 1, .pSetLayouts = &set_layout), &set));
}

static void compute(void) {
    enum { N = 65536 };
    uint32_t *v, base = 1234;
    VkBuffer b = buffer(N * 4, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, (void **)&v);
    memset(v, 0xEE, N * 4);
    UpdateDescriptorSets(dev, 1, S(VkWriteDescriptorSet, VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .dstBinding = 0, .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &(VkDescriptorBufferInfo){ b, 0, N * 4 }), 0, NULL);
    VkPipeline p;
    VkComputePipelineCreateInfo ci = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .layout = layout,
        .stage = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = module(add_comp, sizeof add_comp), .pName = "main" } };
    double t = now();
    CHECK(CreateComputePipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &p));
    printf("compute shader compiled in %.1f ms\n", now() - t);
    begin();
    CmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, p);
    CmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, NULL);
    CmdPushConstants(cb, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 4, &base);
    CmdDispatch(cb, N / 64, 1, 1);
    CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1,
        S(VkMemoryBarrier, VK_STRUCTURE_TYPE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT), 0, NULL, 0, NULL);
    t = run();
    uint64_t wrong = 0;
    for (uint32_t i = 0; i < N; i++) wrong += v[i] != base + i * i;
    printf("ran in %.2f ms\n", t);
    compare("compute", wrong, N);
}

static void to(VkImage i, VkImageLayout a, VkImageLayout b) {
    CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL, 1,
        S(VkImageMemoryBarrier, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT, .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT,
          .oldLayout = a, .newLayout = b, .image = i, .subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 }));
}
static VkImage image(uint32_t w, uint32_t h, VkImageUsageFlags usage, VkImageView *view) {
    VkImage i;
    VkMemoryRequirements r;
    CHECK(CreateImage(dev, S(VkImageCreateInfo, VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D, .format = VK_FORMAT_B8G8R8A8_UNORM, .extent = { w, h, 1 },
        .mipLevels = 1, .arrayLayers = 1, .samples = 1, .tiling = VK_IMAGE_TILING_OPTIMAL, .usage = usage), NULL, &i));
    GetImageMemoryRequirements(dev, i, &r);
    CHECK(BindImageMemory(dev, i, alloc(r, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT), 0));
    CHECK(CreateImageView(dev, S(VkImageViewCreateInfo, VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = i, .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = VK_FORMAT_B8G8R8A8_UNORM,
        .subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 }), NULL, view));
    return i;
}

static VkPipeline draw_pipeline(VkFormat f) {
    VkPipeline p;
    VkPipelineShaderStageCreateInfo st[2] = {
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = module(tri_vert, sizeof tri_vert), .pName = "main" },
        { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = module(tri_frag, sizeof tri_frag), .pName = "main" } };
    VkDynamicState ds[2] = { VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR };
    VkGraphicsPipelineCreateInfo ci = { VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .layout = layout, .stageCount = 2, .pStages = st,
        .pNext = S(VkPipelineRenderingCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO, .colorAttachmentCount = 1, .pColorAttachmentFormats = &f),
        .pVertexInputState = S(VkPipelineVertexInputStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO),
        .pInputAssemblyState = S(VkPipelineInputAssemblyStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST),
        .pViewportState = S(VkPipelineViewportStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, .viewportCount = 1, .scissorCount = 1),
        .pRasterizationState = S(VkPipelineRasterizationStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1),
        .pMultisampleState = S(VkPipelineMultisampleStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1),
        .pColorBlendState = S(VkPipelineColorBlendStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, .attachmentCount = 1,
            .pAttachments = &(VkPipelineColorBlendAttachmentState){ .colorWriteMask = 15 }),
        .pDynamicState = S(VkPipelineDynamicStateCreateInfo, VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO, .dynamicStateCount = 2, .pDynamicStates = ds) };
    double t = now();
    CHECK(CreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &p));
    printf("drawing shaders compiled in %.1f ms\n", now() - t);
    return p;
}
static void record_draw(VkPipeline p, VkImageView view, uint32_t w, uint32_t h) {
    CmdBeginRendering(cb, S(VkRenderingInfo, VK_STRUCTURE_TYPE_RENDERING_INFO, .renderArea = { { 0, 0 }, { w, h } }, .layerCount = 1, .colorAttachmentCount = 1,
        .pColorAttachments = S(VkRenderingAttachmentInfo, VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO, .imageView = view, .imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE)));
    CmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, p);
    CmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
    CmdSetViewport(cb, 0, 1, &(VkViewport){ 0, 0, (float)w, (float)h, 0, 1 });
    CmdSetScissor(cb, 0, 1, &(VkRect2D){ { 0, 0 }, { w, h } });
    CmdDraw(cb, 3, 1, 0, 0);
    CmdEndRendering(cb);
}
/* A small picture filled with blue, for the drawing to read. */
static void texture(void) {
    VkImageView view;
    VkSampler smp;
    VkImage tex = image(16, 16, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, &view);
    CHECK(CreateSampler(dev, S(VkSamplerCreateInfo, VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, .maxLod = 1), NULL, &smp));
    UpdateDescriptorSets(dev, 1, S(VkWriteDescriptorSet, VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .dstBinding = 1, .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .pImageInfo = &(VkDescriptorImageInfo){ smp, view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL }), 0, NULL);
    begin();
    to(tex, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
    CmdClearColorImage(cb, tex, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &(VkClearColorValue){ .float32 = { 0, 0, 1, 0 } }, 1, &(VkImageSubresourceRange){ VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 });
    to(tex, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
    run();
}

static void draw(int times, int pause) {
    enum { W = 256, H = 128 };
    uint8_t *v;
    VkBuffer b = buffer(W * H * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, (void **)&v);
    memset(v, 0xEE, W * H * 4);
    VkImageView view;
    texture();
    VkImage t = image(W, H, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, &view);
    VkPipeline p = draw_pipeline(VK_FORMAT_B8G8R8A8_UNORM);
    uint64_t wrong = 0;
    double ms = 0, t0 = now();
    for (int i = 0; i < times; i++) {
        memset(v, 0xEE, W * H * 4);
        begin();
        to(t, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
        record_draw(p, view, W, H);
        to(t, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
        CmdCopyImageToBuffer(cb, t, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, b, 1, &(VkBufferImageCopy){ .imageSubresource = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1 }, .imageExtent = { W, H, 1 } });
        ms += run();
        for (int y = 0; y < H; y++)
            for (int x = 0; x < W; x++) {
                const uint8_t *q = v + (y * W + x) * 4; /* B G R A: blue from the picture, green down, red across */
                int g = (int)((y + 0.5) / H * 255 + 0.5), r = (int)((x + 0.5) / W * 255 + 0.5);
                wrong += q[0] != 255 || abs(q[1] - g) > 1 || abs(q[2] - r) > 1 || q[3] != 255;
            }
        if (times > 1 && (i + 1) % 100 == 0) printf("%d pictures after %.1f s\n", i + 1, (now() - t0) / 1e3);
#ifdef _WIN32
        if (pause) Sleep(pause);
#endif
    }
    printf("drawn in %.2f ms\n", ms / times);
    compare("draw", wrong, (uint64_t)W * H * times);
}

#ifdef _WIN32
/* The same drawing in a window, through the driver's own window support. */
static void window(double seconds) {
#define W(n) PFN_vk##n n = (void *)gipa(inst, "vk" #n)
    W(CreateWin32SurfaceKHR); W(CreateSwapchainKHR); W(GetSwapchainImagesKHR); W(AcquireNextImageKHR); W(QueuePresentKHR);
    W(GetPhysicalDeviceSurfaceSupportKHR); W(GetPhysicalDeviceSurfaceCapabilitiesKHR);
    HWND hw = CreateWindowA("STATIC", "vktest", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 640, 480, NULL, NULL, GetModuleHandleA(NULL), NULL);
    if (!hw) { printf("window: FAILED, no window (%lu)\n", GetLastError()); bad = 1; return; }
    VkSurfaceKHR s;
    VkSwapchainKHR sc;
    VkBool32 ok = 0;
    VkSurfaceCapabilitiesKHR c;
    CHECK(CreateWin32SurfaceKHR(inst, S(VkWin32SurfaceCreateInfoKHR, VK_STRUCTURE_TYPE_WIN32_SURFACE_CREATE_INFO_KHR, .hinstance = GetModuleHandleA(NULL), .hwnd = hw), NULL, &s));
    CHECK(GetPhysicalDeviceSurfaceSupportKHR(phys, 0, s, &ok));
    CHECK(GetPhysicalDeviceSurfaceCapabilitiesKHR(phys, s, &c));
    uint32_t w = c.currentExtent.width, h = c.currentExtent.height, n = 8, k;
    printf("window %ux%u, presenting %s\n", w, h, ok ? "supported" : "NOT supported");
    CHECK(CreateSwapchainKHR(dev, S(VkSwapchainCreateInfoKHR, VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR, .surface = s, .minImageCount = c.minImageCount, .imageFormat = VK_FORMAT_B8G8R8A8_UNORM,
        .imageExtent = { w, h }, .imageArrayLayers = 1, .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, .preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
        .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR, .presentMode = VK_PRESENT_MODE_FIFO_KHR, .clipped = 1), NULL, &sc));
    VkImage im[8];
    VkImageView vw[8];
    CHECK(GetSwapchainImagesKHR(dev, sc, &n, im));
    for (k = 0; k < n; k++)
        CHECK(CreateImageView(dev, S(VkImageViewCreateInfo, VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = im[k], .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = VK_FORMAT_B8G8R8A8_UNORM,
            .subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 }), NULL, &vw[k]));
    texture();
    VkPipeline p = draw_pipeline(VK_FORMAT_B8G8R8A8_UNORM);
    if (stub) { char v[40]; sprintf(v, "LZ_GPU_PAINT=%u", w * h * 4); _putenv(v); }
    int frames = 0;
    double t = now();
    for (; now() - t < seconds * 1e3; frames++) {
        MSG m;
        while (PeekMessageA(&m, NULL, 0, 0, PM_REMOVE)) DispatchMessageA(&m);
        CHECK(AcquireNextImageKHR(dev, sc, ~0ull, VK_NULL_HANDLE, fence, &k));
        CHECK(WaitForFences(dev, 1, &fence, VK_TRUE, 5000000000ull));
        CHECK(ResetFences(dev, 1, &fence));
        begin();
        to(im[k], VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
        record_draw(p, vw[k], w, h);
        to(im[k], VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
        run();
        CHECK(QueuePresentKHR(queue, S(VkPresentInfoKHR, VK_STRUCTURE_TYPE_PRESENT_INFO_KHR, .swapchainCount = 1, .pSwapchains = &sc, .pImageIndices = &k)));
    }
    t = now() - t;
    printf("window: %d pictures in %.0f ms (%.1f a second)\n", frames, t, frames * 1e3 / t);
}
#endif

int main(int argc, char **argv) {
    const char *e = getenv("LZ_GPU"), *drv = getenv("VKTEST_DRIVER"), *only = argc > 1 ? argv[1] : "";
    setvbuf(stdout, NULL, _IONBF, 0);
#ifdef _WIN32
    /* On Zarus OS a program has no environment of its own to set: these are words here. */
    for (; argc > 1; argc--) {
        if (!strcmp(argv[argc - 1], "stub")) { _putenv("LZ_GPU=stub"); e = "stub"; }
        else if (!strcmp(argv[argc - 1], "trace")) _putenv("LZ_GPU_TRACE=1");
        else break;
    }
    if (argc < 2) only = "";
#endif
    stub = e && !strcmp(e, "stub");
    double t = now();
    void *h = OPEN(drv ? drv : DRIVER);
    if (!h) { printf("the driver %s doesn't load\n", drv ? drv : DRIVER); return 1; }
    printf("driver loaded in %.0f ms\n", now() - t);
    gipa = (PFN_vkGetInstanceProcAddr)SYM(h, GIPA);
#define G(n) n = (PFN_vk##n)gipa(inst, "vk" #n); if (!n) { printf("no vk" #n "\n"); return 1; }
    FNS(G)
    const char *ie[2] = { "VK_KHR_surface", "VK_KHR_win32_surface" }, *de[1] = { "VK_KHR_swapchain" };
    int win = !strcmp(only, "window");
    CHECK(CreateInstance(S(VkInstanceCreateInfo, VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .enabledExtensionCount = win ? 2 : 0, .ppEnabledExtensionNames = ie,
        .pApplicationInfo = S(VkApplicationInfo, VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "vktest", .apiVersion = VK_API_VERSION_1_3)), NULL, &inst));
    IFNS(G)
    uint32_t n = 1;
    VkResult r = EnumeratePhysicalDevices(inst, &n, &phys);
    if (r < 0 || !n) { printf("no chip that the driver knows (%d)\n", r); return 1; }
    GetPhysicalDeviceMemoryProperties(phys, &mem);
    float one = 1;
    CHECK(CreateDevice(phys, S(VkDeviceCreateInfo, VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .enabledExtensionCount = win, .ppEnabledExtensionNames = de,
        .pNext = S(VkPhysicalDeviceVulkan13Features, VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, .dynamicRendering = 1),
        .pQueueCreateInfos = S(VkDeviceQueueCreateInfo, VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &one)), NULL, &dev));
    GetDeviceQueue(dev, 0, 0, &queue);
    printf("device ready after %.0f ms\n", now() - t);
    CHECK(CreateCommandPool(dev, S(VkCommandPoolCreateInfo, VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT), NULL, &pool));
    CHECK(AllocateCommandBuffers(dev, S(VkCommandBufferAllocateInfo, VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool, .commandBufferCount = 1), &cb));
    CHECK(CreateFence(dev, S(VkFenceCreateInfo, VK_STRUCTURE_TYPE_FENCE_CREATE_INFO), NULL, &fence));
    setup_sets();
    if (!*only || !strcmp(only, "info")) info();
    if (!*only || !strcmp(only, "compute")) compute();
    if (!*only || !strcmp(only, "draw")) { int n = argc > 2 ? atoi(argv[2]) : 1; draw(n > 0 ? n : 1, argc > 3 ? atoi(argv[3]) : 0); }
#ifdef _WIN32
    if (win) { double t = argc > 2 ? atof(argv[2]) : 0; window(t > 0 ? t : 5); }
#endif
    CHECK(DeviceWaitIdle(dev));
    printf(bad ? "vktest: FAILED\n" : "vktest: done\n");
    return bad;
}
