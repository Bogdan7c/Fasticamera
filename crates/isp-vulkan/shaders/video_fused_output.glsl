// Выход слитого видео-хвоста `16b`: превью/выходная картинка и, в прямом варианте, картинка swapchain кодера.
//
// * `output_image` (привязка 2, `rgb10_a2`) — картинка «для показа»: выход цепочки `VideoOutputImage` (обычный
//   вариант и прямой с полным превью) или вдвое меньшее превью (`VIDEO_PREVIEW_HALF`). Её читают экран, заполнители,
//   а при полном размере — фото во время записи и дубль кадра. Есть во всех вариантах шейдера.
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

// Записывает ячейку 2×2 готовых пикселей (`c00` — левый верх, `c10` — правее, `c01` — ниже, `c11` — по диагонали;
// `origin` — левый верхний пиксель ячейки, чётные координаты; цвет — RGB, альфа = 1) во все выходы варианта:
//   * картинка кодера (если объявлена) — все четыре пикселя в полном размере;
//   * `output_image`: обычно те же четыре пикселя; при `VIDEO_PREVIEW_HALF` — ОДИН пиксель на ячейку, среднее
//     четырёх уже посчитанных значений, в позиции `origin / 2` (картинка вдвое меньше). Среднее считается по
//     значениям до округления формата, и `imageStore` округляет его ОДИН раз.
void video_store_cell(ivec2 origin, vec3 c00, vec3 c10, vec3 c01, vec3 c11) {
#ifdef VIDEO_DIRECT_ENCODER_OUTPUT_BINDING
    imageStore(encoder_image, origin, vec4(c00, 1.0));
    imageStore(encoder_image, origin + ivec2(1, 0), vec4(c10, 1.0));
    imageStore(encoder_image, origin + ivec2(0, 1), vec4(c01, 1.0));
    imageStore(encoder_image, origin + ivec2(1, 1), vec4(c11, 1.0));
#endif
#ifdef VIDEO_PREVIEW_HALF
    imageStore(output_image, origin / 2, vec4((c00 + c10 + c01 + c11) * 0.25, 1.0));
#else
    imageStore(output_image, origin, vec4(c00, 1.0));
    imageStore(output_image, origin + ivec2(1, 0), vec4(c10, 1.0));
    imageStore(output_image, origin + ivec2(0, 1), vec4(c01, 1.0));
    imageStore(output_image, origin + ivec2(1, 1), vec4(c11, 1.0));
#endif
}
