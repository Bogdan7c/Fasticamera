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
// Картинка дубля кадра (следующая привязка): те же пиксели, другая отметка времени. Пишется, только если в слове
// размещения поднят бит дубля; без дубля привязка указывает на основную картинку и не используется.
layout(set = 0, binding = VIDEO_DIRECT_ENCODER_OUTPUT_BINDING + 1) uniform writeonly image2D encoder_duplicate_image;

// Слово размещения окна кодера (`frame.source_area.w`, зеркало `isp_vulkan::video::placement`):
// биты 0–14 — начало окна по x в выходе цепочки, 15–29 — по y, бит 30 — поворот окна на 180°, бит 31 — дубль.
const uint PLACEMENT_ORIGIN_MASK = 0x7FFFu;
const uint PLACEMENT_ORIGIN_Y_SHIFT = 15u;
const uint PLACEMENT_TURN_BIT = 1u << 30u;
const uint PLACEMENT_DUPLICATE_BIT = 1u << 31u;

// Пишет один пиксель цепочки `chain_pixel` в картинку кодера (и дубль): пиксели вне окна кодера не пишутся,
// поворот на 180° действует внутри окна. Размер окна — размер картинки кодера.
void video_store_encoder_pixel(ivec2 chain_pixel, vec3 color) {
    uint placement = frame.source_area.w;
    ivec2 window_origin = ivec2(int(placement & PLACEMENT_ORIGIN_MASK),
                                int((placement >> PLACEMENT_ORIGIN_Y_SHIFT) & PLACEMENT_ORIGIN_MASK));
    ivec2 window_size = imageSize(encoder_image);
    ivec2 local = chain_pixel - window_origin;
    if (any(lessThan(local, ivec2(0))) || any(greaterThanEqual(local, window_size))) {
        return;
    }
    if ((placement & PLACEMENT_TURN_BIT) != 0u) {
        local = window_size - ivec2(1) - local;
    }
    imageStore(encoder_image, local, vec4(color, 1.0));
    if ((placement & PLACEMENT_DUPLICATE_BIT) != 0u) {
        imageStore(encoder_duplicate_image, local, vec4(color, 1.0));
    }
}
#endif

// Записывает ячейку 2×2 готовых пикселей (`c00` — левый верх, `c10` — правее, `c01` — ниже, `c11` — по диагонали;
// `origin` — левый верхний пиксель ячейки, чётные координаты; цвет — RGB, альфа = 1) во все выходы варианта:
//   * картинка кодера (если объявлена) — все четыре пикселя в полном размере, с учётом окна и поворота;
//   * `output_image`: обычно те же четыре пикселя; при `VIDEO_PREVIEW_HALF` — ОДИН пиксель на ячейку, среднее
//     четырёх уже посчитанных значений, в позиции `origin / 2` (картинка вдвое меньше). Среднее считается по
//     значениям до округления формата, и `imageStore` округляет его ОДИН раз.
void video_store_cell(ivec2 origin, vec3 c00, vec3 c10, vec3 c01, vec3 c11) {
#ifdef VIDEO_DIRECT_ENCODER_OUTPUT_BINDING
    video_store_encoder_pixel(origin, c00);
    video_store_encoder_pixel(origin + ivec2(1, 0), c10);
    video_store_encoder_pixel(origin + ivec2(0, 1), c01);
    video_store_encoder_pixel(origin + ivec2(1, 1), c11);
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
