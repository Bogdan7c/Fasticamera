// Выход слитого видео-хвоста `16b`: превью/выходная картинка и, в прямом варианте, картинка swapchain кодера.
//
// * `output_image` (привязка 2, `rgb10_a2`) — выход цепочки `VideoOutputImage`: её читают экран, фото во время
//   записи, дубль кадра и заполнители. Есть в обоих вариантах шейдера.
// * `encoder_image` — картинка swapchain видеокодера БЕЗ квалификатора формата (формат выбирает поверхность:
//   `R8G8B8A8_UNORM` для SDR или `A2B10G10R10_UNORM` для 10 бит). Объявляется только в прямом варианте, когда
//   включающий файл определил `VIDEO_DIRECT_ENCODER_OUTPUT_BINDING`; запись без формата требует
//   `shaderStorageImageWriteWithoutFormat`, поэтому обычный вариант её не использует и работает на любом устройстве.
//
// Пиксель кодера получает то же значение, что и `output_image`; `imageStore` сам округляет до формата картинки
// ОДИН раз (прежний путь через перенос в 8 бит округлял дважды: сначала до 10 бит, потом до 8).

layout(set = 0, binding = 2, rgb10_a2) uniform writeonly image2D output_image;
#ifdef VIDEO_DIRECT_ENCODER_OUTPUT_BINDING
layout(set = 0, binding = VIDEO_DIRECT_ENCODER_OUTPUT_BINDING) uniform writeonly image2D encoder_image;
#endif

// Записывает готовый пиксель `color` (RGB, альфа = 1) в позицию `position` всех выходов варианта.
void video_store_pixel(ivec2 position, vec3 color) {
    vec4 texel = vec4(color, 1.0);
    imageStore(output_image, position, texel);
#ifdef VIDEO_DIRECT_ENCODER_OUTPUT_BINDING
    imageStore(encoder_image, position, texel);
#endif
}
