#version 450
#extension GL_GOOGLE_include_directive : require
// Карточка PiP поверх уже записанного основного кадра (цель загружается, `loadOp = LOAD`, смешивание предумноженное).
#define PIP_CARD_OVER
#include "image_compositor_pip_core.glsl"
