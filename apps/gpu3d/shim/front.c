/* The names a Windows program asks vulkan-1.dll for. Mesa builds a driver that the
 * Khronos loader would open; with these the same DLL can also stand in the loader's
 * place (there is one chip and one driver here). */
#include <string.h>
#include <vulkan/vulkan.h>
#include <vulkan/vk_icd.h>

__declspec(dllexport) VkResult VKAPI_CALL vkEnumerateInstanceLayerProperties(uint32_t *count, VkLayerProperties *p) {
    (void)p;
    *count = 0;
    return VK_SUCCESS;
}
static VkResult VKAPI_CALL device_layers(VkPhysicalDevice d, uint32_t *count, VkLayerProperties *p) {
    (void)d;
    return vkEnumerateInstanceLayerProperties(count, p);
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetInstanceProcAddr(VkInstance instance, const char *name);

__declspec(dllexport) PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance, const char *name) {
    if (!name) return NULL;
    if (!strcmp(name, "vkGetInstanceProcAddr")) return (PFN_vkVoidFunction)vkGetInstanceProcAddr;
    if (!strcmp(name, "vkEnumerateInstanceLayerProperties"))
        return (PFN_vkVoidFunction)vkEnumerateInstanceLayerProperties;
    if (instance && !strcmp(name, "vkEnumerateDeviceLayerProperties")) return (PFN_vkVoidFunction)device_layers;
    return vk_icdGetInstanceProcAddr(instance, name);
}
