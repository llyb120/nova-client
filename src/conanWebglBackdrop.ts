import kidBaseUrl from "./assets/conan/kid-base.webp";
import kidJacketUrl from "./assets/conan/kid-jacket.webp";
import kidHairUrl from "./assets/conan/kid-hair.webp";
import kidCapeUnderUrl from "./assets/conan/kid-cape-under.webp";
import kidCapeUpperUrl from "./assets/conan/kid-cape-upper.webp";
import haiBaseUrl from "./assets/conan/hai-base.webp";
import haiBranchUrl from "./assets/conan/hai-branch.webp";
import haiFlowerUrl from "./assets/conan/hai-flower.webp";
import haiSkirtUrl from "./assets/conan/hai-skirt.webp";
import haiCoatUrl from "./assets/conan/hai-coat.webp";
import haiHairInnerUrl from "./assets/conan/hai-hair-inner.webp";
import haiHairLocksUrl from "./assets/conan/hai-hair-locks.webp";
import haiHairWispsUrl from "./assets/conan/hai-hair-wisps.webp";

/**
 * 《名侦探柯南》双主题（基德 · 月下の奇術師 / 灰原哀 · 霁雪初晴）GPU WebGL 多层视差物理渲染引擎：
 * - 拆分独立轻量化着色器（静底直通 + 基德物理 + 灰原哀物理），降低集显 SIMD 寄存器压力；
 * - 基德：双层 3D 披风错层翻卷（上层月光白帆覆盖下层钢蓝暗面折摆）+ 不可伸长布料定长内缩 + 碎发与西装下摆联动；
 * - 灰原哀：三层 Live2D 分离短发（内层主体卷发 / 外层飘逸发束 / 凌空飞丝）+ 白大褂与百褶裙独立开合 + 雪枝与瓶花纯定长弧摆；
 * - 完整上下文丢失保护与自愈：任何 webglcontextlost 或未就绪状态下立即隐藏 WebGL 画布并无痕展示静态底图，杜绝白屏，待 contextrestored 后自动恢复。
 */

export type ConanThemeMode = "kid-dark" | "haibara-light";

type LayerKey =
  | "kidBase"
  | "kidJacket"
  | "kidHair"
  | "kidCapeUnder"
  | "kidCapeUpper"
  | "haiBase"
  | "haiBranch"
  | "haiFlower"
  | "haiSkirt"
  | "haiCoat"
  | "haiHairInner"
  | "haiHairLocks"
  | "haiHairWisps";

const IMG_W = 1344;
const IMG_H = 756;
const MAX_BACKING_DIM = 2048;

const LAYER_URLS: Record<LayerKey, string> = {
  kidBase: kidBaseUrl,
  kidJacket: kidJacketUrl,
  kidHair: kidHairUrl,
  kidCapeUnder: kidCapeUnderUrl,
  kidCapeUpper: kidCapeUpperUrl,
  haiBase: haiBaseUrl,
  haiBranch: haiBranchUrl,
  haiFlower: haiFlowerUrl,
  haiSkirt: haiSkirtUrl,
  haiCoat: haiCoatUrl,
  haiHairInner: haiHairInnerUrl,
  haiHairLocks: haiHairLocksUrl,
  haiHairWisps: haiHairWispsUrl,
};

const LAYER_RECTS: Record<LayerKey, readonly [number, number, number, number]> = {
  kidBase: [0, 0, 1344, 756],
  kidJacket: [922, 314, 142, 82],
  kidHair: [934, 128, 94, 54],
  kidCapeUnder: [944, 44, 400, 296],
  kidCapeUpper: [944, 44, 400, 296],
  haiBase: [0, 0, 1344, 756],
  haiBranch: [1054, 46, 290, 208],
  haiFlower: [1124, 294, 86, 88],
  haiSkirt: [712, 444, 348, 296],
  haiCoat: [712, 444, 348, 296],
  haiHairInner: [790, 108, 222, 168],
  haiHairLocks: [790, 108, 222, 168],
  haiHairWisps: [790, 108, 222, 168],
};

const THEME_KEYS: Record<ConanThemeMode, readonly LayerKey[]> = {
  "kid-dark": ["kidBase", "kidJacket", "kidHair", "kidCapeUnder", "kidCapeUpper"],
  "haibara-light": [
    "haiBase",
    "haiBranch",
    "haiFlower",
    "haiSkirt",
    "haiCoat",
    "haiHairInner",
    "haiHairLocks",
    "haiHairWisps",
  ],
};

const VS_SRC = `
attribute vec2 aPos;
uniform vec2 uViewport;
uniform vec4 uQuadArt;
uniform vec3 uLayout;
varying vec2 vArtPos;

void main() {
  vec2 art = uQuadArt.xy + aPos * uQuadArt.zw;
  vArtPos = art;
  vec2 screen = uLayout.xy + art * uLayout.z;
  vec2 clip = (screen / uViewport) * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
}
`;

// 静态底图专用极简直通着色器：避免全屏 1344×756 像素背负物理分支寄存器压力
const FS_BASE_SRC = `
precision mediump float;

uniform sampler2D uTex;
uniform vec4 uTexArt;
varying vec2 vArtPos;

void main() {
  vec2 uv = (vArtPos - uTexArt.xy) / uTexArt.zw;
  if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
    gl_FragColor = vec4(0.0);
    return;
  }
  gl_FragColor = texture2D(uTex, uv);
}
`;

const FS_COMMON = `
precision highp float;

uniform sampler2D uTex;
uniform vec4 uTexArt;
uniform int uMode;
uniform float uPhase;
uniform float uWind;
uniform float uAmp;

varying vec2 vArtPos;

vec4 sampleArt(vec2 artP) {
  vec2 uv = (artP - uTexArt.xy) / uTexArt.zw;
  if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0) {
    return vec4(0.0);
  }
  return texture2D(uTex, uv);
}

// GLSL ES 1.00 安全幂次：规避 ANGLE D3D11 在 x <= 0 时产生未定义或 NaN
float safePow(float x, float y) {
  return x <= 0.0001 ? 0.0 : pow(x, y);
}

// 刚体定长逆旋转：严格保持发丝/树枝/衣摆长度与描边粗细，绝不产生橡皮筋拉伸感
vec2 rotAround(vec2 p, vec2 pivot, float theta) {
  float cs = cos(-theta);
  float sn = sin(-theta);
  vec2 r = p - pivot;
  return pivot + vec2(r.x * cs - r.y * sn, r.x * sn + r.y * cs);
}

// 预乘 Alpha 织物明暗折光，保护黑色动漫线稿不被冲淡发灰
vec4 applyClothShade(vec4 pm, float shade, vec3 tintMul) {
  if (pm.a < 0.004) return pm;
  vec3 rgb = pm.rgb / pm.a;
  float lum = dot(rgb, vec3(0.299, 0.587, 0.114));
  float inkProtect = smoothstep(0.20, 0.46, lum);
  vec3 factor = mix(vec3(1.0), vec3(1.0) + shade * tintMul, inkProtect);
  rgb = clamp(rgb * factor, 0.0, 1.0);
  return vec4(rgb * pm.a, pm.a);
}
`;

// 基德专属物理着色器（西装下摆 / 碎发 / 3D 双层披风）
const FS_KID_SRC = `
${FS_COMMON}

void main() {
  vec2 p = vArtPos;

  // Mode 1: 基德白西装后开衩下摆轻拂
  if (uMode == 1) {
    float v = clamp((p.y - 328.0) / 62.0, 0.0, 1.0);
    float flex = v * v;
    float gust = uWind - 0.36;
    float sideLag = step(1019.0, p.x) * 0.45;
    float ph = uPhase * 0.95 - 0.40 - sideLag - v * 0.55;
    float theta = flex * (-gust * 0.028 + sin(ph) * (0.018 + uWind * 0.014)) * uAmp;
    vec4 c = sampleArt(rotAround(p, vec2(990.0, 324.0), theta));
    gl_FragColor = applyClothShade(c, cos(ph) * flex * 0.04 * uAmp, vec3(0.92, 0.98, 1.12));
    return;
  }

  // Mode 2: 基德礼帽下黑色碎发定长弧拂
  if (uMode == 2) {
    float u = clamp((p.x - 968.0) / 52.0, 0.0, 1.0);
    float brimY = mix(154.0, 131.0, u);
    float brimDist = clamp((p.y - brimY) / 22.0, 0.0, 1.0);
    float flex = safePow(u, 1.25) * (0.42 + 0.58 * brimDist);
    float gust = uWind - 0.35;
    float ph = uPhase * 1.42 - u * 2.2;
    float theta = flex * (-gust * 0.036 + sin(ph) * (0.022 + uWind * 0.018)) * uAmp;
    gl_FragColor = sampleArt(rotAround(p, vec2(968.0, 148.0), theta));
    return;
  }

  // Mode 31: 基德 3D 披风下层钢蓝暗面折摆（滞后 0.78 rad 形成真前后错层视差）
  if (uMode == 31) {
    float s = clamp((p.x - 952.0) / 392.0, 0.0, 1.0);
    float u = clamp((p.x - 1020.0) / 324.0, 0.0, 1.0);
    float flex = smoothstep(0.0, 0.08, u) * (0.30 * u + 0.70 * u * u);
    float botEdge = mix(248.0, 326.0, safePow(clamp((p.x - 1055.0) / 285.0, 0.0, 1.0), 1.08));
    float v = clamp((p.y - 175.0) / max(55.0, botEdge - 175.0), 0.0, 1.0);

    float gust = uWind - 0.36;
    float ph1 = uPhase - 0.78 - s * 2.65 - v * 0.42;
    float ph2 = uPhase * 1.62 - 0.65 - s * 4.85 + 1.1;

    float waveAmp = (5.8 + uWind * 5.6) * uAmp;
    float waveY = sin(ph1) + sin(ph2) * (0.20 * smoothstep(0.32, 0.92, s));
    float dy = flex * (0.72 + 0.46 * v) * (waveY * waveAmp - gust * 7.2 * uAmp);

    float slope = (2.65 / 392.0) * flex * waveAmp * cos(ph1);
    float dxFore = -s * 392.0 * 0.42 * (slope * slope);
    float dxSail = flex * gust * 4.2 * uAmp;
    float dx = dxSail + dxFore;
    float edgeLock = smoothstep(1343.0, 1320.0, p.x);
    dx = mix(max(0.0, dx), dx, edgeLock);

    vec4 c = sampleArt(p - vec2(dx, dy));
    float upperWave = sin(uPhase - s * 2.65);
    float openLight = (upperWave - sin(ph1)) * 0.045 * flex * uAmp;
    float sh = cos(ph1) * 0.085 * flex * uAmp + openLight;
    gl_FragColor = applyClothShade(c, sh, vec3(0.86, 0.94, 1.18));
    return;
  }

  // Mode 32: 基德 3D 披风上层月光白帆 + 肩背披肩（从肩扣下方一路连贯翻涌）
  if (uMode == 32) {
    float pinY = mix(195.0, 189.0, clamp((p.x - 950.0) / 98.0, 0.0, 1.0));
    float claspGuard = mix(smoothstep(pinY + 2.0, pinY + 14.0, p.y), 1.0, smoothstep(1042.0, 1068.0, p.x));
    claspGuard *= smoothstep(948.0, 962.0, p.x);

    float cowlV = clamp((p.y - pinY - 3.0) / 60.0, 0.0, 1.0);
    float cowlU = smoothstep(950.0, 1004.0, p.x);
    float cowlFlex = safePow(cowlV, 1.12) * cowlU * 0.28;

    float u = clamp((p.x - 1016.0) / 328.0, 0.0, 1.0);
    float wingFlex = smoothstep(0.0, 0.07, u) * (0.30 * u + 0.70 * u * u);
    float flex = max(cowlFlex, wingFlex) * claspGuard;

    float uWing = clamp((p.x - 1058.0) / 270.0, 0.0, 1.0);
    float topEdge = mix(190.0, 52.0, safePow(uWing, 0.90));
    float foldEdge = mix(252.0, 190.0, smoothstep(1040.0, 1270.0, p.x));
    float v = clamp((p.y - topEdge) / max(42.0, foldEdge - topEdge), 0.0, 1.0);

    float s = clamp((p.x - 952.0) / 392.0, 0.0, 1.0);
    float gust = uWind - 0.36;
    float ph1 = uPhase - s * 2.65 - v * 0.35;
    float ph2 = uPhase * 1.68 - s * 5.00 + 0.65;

    float waveAmp = (6.4 + uWind * 5.8) * uAmp;
    float waveY = sin(ph1) + sin(ph2) * (0.18 * smoothstep(0.28, 0.88, s));
    float dy = flex * (0.66 + 0.44 * v) * (waveY * waveAmp - gust * 9.2 * uAmp);

    float slope = (2.65 / 392.0) * flex * waveAmp * cos(ph1);
    float dxFore = -s * 392.0 * 0.42 * (slope * slope);
    float dxSail = flex * gust * 4.8 * uAmp;
    float dx = dxSail + dxFore;

    vec4 c = sampleArt(p - vec2(dx, dy));
    float sh = (cos(ph1) * 0.78 + cos(ph2) * 0.22 * smoothstep(0.25, 0.9, s)) * flex * 0.105 * uAmp;
    gl_FragColor = applyClothShade(c, sh, vec3(0.90, 0.97, 1.15));
    return;
  }

  gl_FragColor = sampleArt(p);
}
`;

// 灰原哀专属物理着色器（雪枝 / 瓶花 / 百褶裙 / 白大褂 / 三层短发）
const FS_HAI_SRC = `
${FS_COMMON}

vec2 haibaraInnerHairSrc(vec2 p, float gust) {
  vec2 scalpPivot = vec2(908.0, 128.0);
  float nx = (p.x - 904.0) / 86.0;
  float crownY = 114.0 + nx * nx * 22.0;
  float v = clamp((p.y - crownY) / 128.0, 0.0, 1.0);
  float flex = smoothstep(0.06, 0.96, v);
  float uWindDir = clamp((1004.0 - p.x) / 206.0, 0.0, 1.0);
  float ph = uPhase * 0.92 - 0.42 - uWindDir * 1.35 - v * 0.65;
  float theta = flex * (gust * 0.032 + sin(ph) * (0.015 + uWind * 0.014)) * uAmp;
  return rotAround(p, scalpPivot, theta);
}

void main() {
  vec2 p = vArtPos;

  // Mode 4: 灰原哀右上雪枝冬花（定长木质悬臂弧摆）
  if (uMode == 4) {
    vec2 anchor = vec2(1344.0, 96.0);
    float u = clamp((1344.0 - p.x) / 290.0, 0.0, 1.0);
    float flex = safePow(u, 1.38);
    float gust = uWind - 0.34;
    float ph = uPhase * 0.66 - u * 1.45;
    float theta = flex * (-gust * 0.036 + sin(ph) * (0.016 + uWind * 0.012)) * uAmp;
    gl_FragColor = sampleArt(rotAround(p, anchor, theta));
    return;
  }

  // Mode 5: 灰原哀锥形瓶中冬花（瓶口枢轴轻点）
  if (uMode == 5) {
    vec2 pivot = vec2(1174.0, 376.0);
    float hFrac = clamp((pivot.y - p.y) / 76.0, 0.0, 1.0);
    float flex = safePow(hFrac, 1.12);
    float gust = uWind - 0.34;
    float theta = flex * (-gust * 0.055 + sin(uPhase * 0.92 + 0.5) * (0.028 + uWind * 0.022)) * uAmp;
    gl_FragColor = sampleArt(rotAround(p, pivot, theta));
    return;
  }

  // Mode 61: 灰原哀下层深色百褶裙（独立较轻布料惯性）
  if (uMode == 61) {
    vec2 pivot = vec2(902.0, 530.0);
    float v = clamp((p.y - 548.0) / 184.0, 0.0, 1.0);
    float flex = safePow(v, 1.15);
    float uWindDir = clamp((1015.0 - p.x) / 225.0, 0.0, 1.0);
    float gust = uWind - 0.34;
    float ph = uPhase * 1.02 - 0.32 - uWindDir * 1.55 - v * 0.55;
    float theta = flex * (gust * 0.038 + sin(ph) * (0.018 + uWind * 0.014)) * uAmp;
    vec4 c = sampleArt(rotAround(p, pivot, theta));
    gl_FragColor = applyClothShade(c, cos(ph) * flex * 0.05 * uAmp, vec3(1.04, 1.01, 0.96));
    return;
  }

  // Mode 62: 灰原哀上层镂空开衩白大褂（右袖口锁死，左大褂翼随风开合露出独立百褶裙）
  if (uMode == 62) {
    float anchorY = mix(486.0, 568.0, smoothstep(862.0, 956.0, p.x));
    float v = clamp((p.y - anchorY) / (724.0 - anchorY), 0.0, 1.0);
    float tailBoost = smoothstep(885.0, 728.0, p.x);
    float rightHemBoost = smoothstep(955.0, 1048.0, p.x) * 0.25;
    float flex = safePow(v, 1.16) * (0.44 + 0.78 * tailBoost + rightHemBoost);

    float uWindDir = clamp((1054.0 - p.x) / 338.0, 0.0, 1.0);
    float gust = uWind - 0.34;
    float ph = uPhase * 0.84 - 0.72 - uWindDir * 1.75 - v * 0.65;
    vec2 pivot = vec2(mix(856.0, 940.0, smoothstep(780.0, 980.0, p.x)), anchorY);
    float theta = flex * (gust * 0.052 + sin(ph) * (0.026 + uWind * 0.020)) * uAmp;
    vec2 src = rotAround(p, pivot, theta);
    src.y += tailBoost * flex * (gust * 2.2 - sin(ph) * 1.4) * uAmp;
    vec4 c = sampleArt(src);
    gl_FragColor = applyClothShade(c, cos(ph) * flex * 0.065 * uAmp, vec3(1.06, 1.02, 0.92));
    return;
  }

  // Mode 71: 灰原哀短发内层主体卷发（定长圆弧稳重微摆）
  if (uMode == 71) {
    float gust = uWind - 0.34;
    vec4 c = sampleArt(haibaraInnerHairSrc(p, gust));
    float v = clamp((p.y - 122.0) / 140.0, 0.0, 1.0);
    float sh = cos(uPhase * 0.92 - 0.42 - v * 0.65) * v * 0.045 * uAmp;
    gl_FragColor = applyClothShade(c, sh, vec3(1.14, 1.02, 0.86));
    return;
  }

  // Mode 72: 灰原哀短发外层左右飘逸发束（发根对齐内层，发梢更轻盈领先掠过）
  if (uMode == 72) {
    float gust = uWind - 0.34;
    vec2 src = haibaraInnerHairSrc(p, gust);
    float isLeft = smoothstep(878.0, 812.0, p.x);
    float isRight = smoothstep(948.0, 996.0, p.x);
    float v = clamp((p.y - 134.0) / 122.0, 0.0, 1.0);

    float phL = uPhase * 1.04 - 0.12 - isLeft * 0.85 - v * 0.55;
    float phR = uPhase * 1.08 + 0.35 - v * 0.50;

    float extraL = isLeft * (0.45 + 0.55 * v) * (gust * 0.058 + sin(phL) * (0.032 + uWind * 0.024)) * uAmp;
    float extraR = isRight * (0.42 + 0.58 * v) * (gust * 0.044 + sin(phR) * (0.024 + uWind * 0.018)) * uAmp;

    if (isLeft > 0.001) {
      src = rotAround(src, vec2(878.0, 146.0), extraL);
      src.y += isLeft * v * max(0.0, gust) * 2.2 * uAmp;
    }
    if (isRight > 0.001) {
      src = rotAround(src, vec2(950.0, 148.0), extraR);
    }

    vec4 c = sampleArt(src);
    float sunSide = smoothstep(860.0, 988.0, p.x);
    float sh = cos(mix(phL, phR, sunSide)) * (isLeft + isRight) * (0.4 + 0.6 * sunSide) * 0.075 * uAmp;
    gl_FragColor = applyClothShade(c, sh, vec3(1.18, 1.03, 0.82));
    return;
  }

  // Mode 73: 灰原哀最外层凌空飞丝（最轻盈领先飘起与落回）
  if (uMode == 73) {
    float gust = uWind - 0.34;
    vec2 src = p;
    if (p.x < 900.0) {
      vec2 rootL = vec2(862.0, 146.0);
      float dist = clamp(length(p - rootL) / 76.0, 0.0, 1.0);
      float flex = safePow(dist, 1.12);
      float ph = uPhase * 1.26 + 0.45 - dist * 1.2;
      float theta = flex * (gust * 0.095 + sin(ph) * (0.052 + uWind * 0.036)) * uAmp;
      src = rotAround(p, rootL, theta);
    } else {
      vec2 rootR = vec2(976.0, 152.0);
      float dist = clamp(length(p - rootR) / 34.0, 0.0, 1.0);
      float flex = safePow(dist, 1.05);
      float ph = uPhase * 1.32 + 0.85 - dist * 0.9;
      float theta = flex * (gust * 0.085 + sin(ph) * (0.048 + uWind * 0.032)) * uAmp;
      src = rotAround(p, rootR, theta);
    }
    gl_FragColor = sampleArt(src);
    return;
  }

  gl_FragColor = sampleArt(p);
}
`;

interface ProgramBundle {
  program: WebGLProgram;
  aPos: number;
  viewport: WebGLUniformLocation | null;
  quadArt: WebGLUniformLocation | null;
  layout: WebGLUniformLocation | null;
  tex: WebGLUniformLocation | null;
  texArt: WebGLUniformLocation | null;
  mode: WebGLUniformLocation | null;
  phase: WebGLUniformLocation | null;
  wind: WebGLUniformLocation | null;
  amp: WebGLUniformLocation | null;
}

export interface ConanWebglController {
  /** 渲染一帧（若该主题纹理尚未加载完毕或无 WebGL 支持则返回 false，由静态 CSS 背景无痕兜底） */
  render: (
    mode: ConanThemeMode,
    width: number,
    height: number,
    wind: number,
    phase: number,
    reduced: boolean,
  ) => boolean;
  /** 切离柯南主题时释放画布缓冲并清除就绪标记 */
  release: () => void;
  /** 组件卸载时彻底销毁所有 GPU 资源 */
  dispose: () => void;
}

export function createConanWebglController(
  canvas: HTMLCanvasElement,
  onThemeReady?: (mode: ConanThemeMode) => void,
): ConanWebglController {
  let gl: WebGLRenderingContext | null = null;
  let glFailed = false;
  let contextLost = false;
  let baseProg: ProgramBundle | null = null;
  let kidProg: ProgramBundle | null = null;
  let haiProg: ProgramBundle | null = null;
  let quadBuf: WebGLBuffer | null = null;
  let disposed = false;
  let activeReadyTheme: ConanThemeMode | null = null;

  const textures = new Map<LayerKey, WebGLTexture>();
  const images = new Map<LayerKey, HTMLImageElement>();
  const startedThemes = new Set<ConanThemeMode>();

  const setReadyAttr = (mode: ConanThemeMode | null) => {
    if (activeReadyTheme === mode) return;
    activeReadyTheme = mode;
    const host = canvas.parentElement;
    if (mode) {
      canvas.dataset.conanGl = mode;
      if (host) host.dataset.conanGl = mode;
    } else {
      delete canvas.dataset.conanGl;
      if (host) delete host.dataset.conanGl;
    }
  };

  const compileShader = (ctx: WebGLRenderingContext, type: number, src: string): WebGLShader | null => {
    const shader = ctx.createShader(type);
    if (!shader) return null;
    ctx.shaderSource(shader, src);
    ctx.compileShader(shader);
    if (!ctx.getShaderParameter(shader, ctx.COMPILE_STATUS)) {
      ctx.deleteShader(shader);
      return null;
    }
    return shader;
  };

  const linkProgram = (ctx: WebGLRenderingContext, fsSrc: string): ProgramBundle | null => {
    const vs = compileShader(ctx, ctx.VERTEX_SHADER, VS_SRC);
    const fs = compileShader(ctx, ctx.FRAGMENT_SHADER, fsSrc);
    if (!vs || !fs) {
      if (vs) ctx.deleteShader(vs);
      if (fs) ctx.deleteShader(fs);
      return null;
    }
    const prog = ctx.createProgram();
    if (!prog) {
      ctx.deleteShader(vs);
      ctx.deleteShader(fs);
      return null;
    }
    ctx.attachShader(prog, vs);
    ctx.attachShader(prog, fs);
    ctx.linkProgram(prog);
    ctx.deleteShader(vs);
    ctx.deleteShader(fs);
    if (!ctx.getProgramParameter(prog, ctx.LINK_STATUS)) {
      ctx.deleteProgram(prog);
      return null;
    }
    const aPos = ctx.getAttribLocation(prog, "aPos");
    const texLoc = ctx.getUniformLocation(prog, "uTex");
    ctx.useProgram(prog);
    ctx.uniform1i(texLoc, 0);
    return {
      program: prog,
      aPos,
      viewport: ctx.getUniformLocation(prog, "uViewport"),
      quadArt: ctx.getUniformLocation(prog, "uQuadArt"),
      layout: ctx.getUniformLocation(prog, "uLayout"),
      tex: texLoc,
      texArt: ctx.getUniformLocation(prog, "uTexArt"),
      mode: ctx.getUniformLocation(prog, "uMode"),
      phase: ctx.getUniformLocation(prog, "uPhase"),
      wind: ctx.getUniformLocation(prog, "uWind"),
      amp: ctx.getUniformLocation(prog, "uAmp"),
    };
  };

  const uploadTexture = (ctx: WebGLRenderingContext, key: LayerKey, img: HTMLImageElement) => {
    if (ctx.isContextLost()) return;
    const existing = textures.get(key);
    if (existing) ctx.deleteTexture(existing);
    const tex = ctx.createTexture();
    if (!tex) return;
    ctx.bindTexture(ctx.TEXTURE_2D, tex);
    ctx.pixelStorei(ctx.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
    ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_WRAP_S, ctx.CLAMP_TO_EDGE);
    ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_WRAP_T, ctx.CLAMP_TO_EDGE);
    ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_MIN_FILTER, ctx.LINEAR);
    ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_MAG_FILTER, ctx.LINEAR);
    ctx.texImage2D(ctx.TEXTURE_2D, 0, ctx.RGBA, ctx.RGBA, ctx.UNSIGNED_BYTE, img);
    textures.set(key, tex);
  };

  const clearGlObjects = () => {
    textures.clear();
    baseProg = null;
    kidProg = null;
    haiProg = null;
    quadBuf = null;
  };

  const initGL = (): WebGLRenderingContext | null => {
    if (disposed || glFailed || contextLost) return null;
    if (gl) {
      if (gl.isContextLost()) {
        contextLost = true;
        clearGlObjects();
        setReadyAttr(null);
        return null;
      }
      if (baseProg && kidProg && haiProg && quadBuf) return gl;
    }

    let ctx: WebGLRenderingContext | null = null;
    try {
      ctx = canvas.getContext("webgl", {
        alpha: true,
        premultipliedAlpha: true,
        antialias: false,
        depth: false,
        stencil: false,
        // 使用 low-power 避免笔记本/双显卡与 Intel 集显在 WebView2 下切换高功耗设备触发上下文丢失
        powerPreference: "low-power",
      });
    } catch {
      glFailed = true;
      return null;
    }
    if (!ctx) {
      glFailed = true;
      return null;
    }
    if (ctx.isContextLost()) {
      contextLost = true;
      clearGlObjects();
      setReadyAttr(null);
      return null;
    }

    const bProg = linkProgram(ctx, FS_BASE_SRC);
    const kProg = bProg ? linkProgram(ctx, FS_KID_SRC) : null;
    const hProg = kProg ? linkProgram(ctx, FS_HAI_SRC) : null;
    const buf = hProg ? ctx.createBuffer() : null;
    if (!bProg || !kProg || !hProg || !buf) {
      if (bProg) ctx.deleteProgram(bProg.program);
      if (kProg) ctx.deleteProgram(kProg.program);
      if (hProg) ctx.deleteProgram(hProg.program);
      if (buf) ctx.deleteBuffer(buf);
      if (ctx.isContextLost()) {
        contextLost = true;
        clearGlObjects();
        setReadyAttr(null);
      } else {
        glFailed = true;
      }
      return null;
    }

    ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
    ctx.bufferData(ctx.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 1]), ctx.STATIC_DRAW);
    ctx.enable(ctx.BLEND);
    ctx.blendFunc(ctx.ONE, ctx.ONE_MINUS_SRC_ALPHA);

    gl = ctx;
    baseProg = bProg;
    kidProg = kProg;
    haiProg = hProg;
    quadBuf = buf;

    // 恢复已解码完成的图片纹理（用于 contextrestored）
    for (const [k, im] of images) {
      if (im.complete && im.naturalWidth > 0) {
        uploadTexture(ctx, k, im);
      }
    }
    return ctx;
  };

  const isThemeReady = (mode: ConanThemeMode): boolean => {
    for (const k of THEME_KEYS[mode]) {
      if (!textures.has(k)) return false;
    }
    return true;
  };

  const ensureThemeTextures = (mode: ConanThemeMode) => {
    if (startedThemes.has(mode)) return;
    startedThemes.add(mode);
    for (const key of THEME_KEYS[mode]) {
      const im = new Image();
      im.decoding = "async";
      im.onload = () => {
        if (disposed || contextLost) return;
        const ctx = initGL();
        if (!ctx || ctx.isContextLost()) return;
        uploadTexture(ctx, key, im);
        if (isThemeReady(mode)) {
          onThemeReady?.(mode);
        }
      };
      im.onerror = () => {
        startedThemes.delete(mode);
      };
      im.src = LAYER_URLS[key];
      images.set(key, im);
    }
  };

  const bindProgram = (
    ctx: WebGLRenderingContext,
    bundle: ProgramBundle,
    width: number,
    height: number,
    ox: number,
    oy: number,
    scale: number,
  ) => {
    ctx.useProgram(bundle.program);
    ctx.bindBuffer(ctx.ARRAY_BUFFER, quadBuf);
    if (bundle.aPos >= 0) {
      ctx.enableVertexAttribArray(bundle.aPos);
      ctx.vertexAttribPointer(bundle.aPos, 2, ctx.FLOAT, false, 0, 0);
    }
    ctx.uniform2f(bundle.viewport, width, height);
    ctx.uniform3f(bundle.layout, ox, oy, scale);
  };

  const drawLayer = (
    ctx: WebGLRenderingContext,
    bundle: ProgramBundle,
    key: LayerKey,
    shaderMode: number,
    pad: number,
    phase: number,
    wind: number,
    amp: number,
  ) => {
    const tex = textures.get(key);
    if (!tex) return;
    const [x0, y0, rw, rh] = LAYER_RECTS[key];
    ctx.bindTexture(ctx.TEXTURE_2D, tex);
    ctx.uniform4f(bundle.texArt, x0, y0, rw, rh);
    ctx.uniform4f(bundle.quadArt, x0 - pad, y0 - pad, rw + pad * 2, rh + pad * 2);
    if (bundle.mode) ctx.uniform1i(bundle.mode, shaderMode);
    if (bundle.phase) ctx.uniform1f(bundle.phase, phase);
    if (bundle.wind) ctx.uniform1f(bundle.wind, wind);
    if (bundle.amp) ctx.uniform1f(bundle.amp, amp);
    ctx.drawArrays(ctx.TRIANGLES, 0, 6);
  };

  const onContextLost = (ev: Event) => {
    ev.preventDefault();
    contextLost = true;
    clearGlObjects();
    setReadyAttr(null);
  };

  const onContextRestored = () => {
    if (disposed) return;
    contextLost = false;
    glFailed = false;
    clearGlObjects();
    const ctx = initGL();
    if (!ctx) return;
    const t = document.documentElement.dataset.theme;
    if ((t === "kid-dark" || t === "haibara-light") && isThemeReady(t)) {
      onThemeReady?.(t);
    }
  };

  canvas.addEventListener("webglcontextlost", onContextLost);
  canvas.addEventListener("webglcontextrestored", onContextRestored);

  const render = (
    mode: ConanThemeMode,
    width: number,
    height: number,
    wind: number,
    phase: number,
    reduced: boolean,
  ): boolean => {
    if (disposed || contextLost || width <= 0 || height <= 0) {
      setReadyAttr(null);
      return false;
    }
    const ctx = initGL();
    if (!ctx || !baseProg || !kidProg || !haiProg || !quadBuf || ctx.isContextLost()) {
      if (ctx?.isContextLost()) {
        contextLost = true;
        clearGlObjects();
      }
      setReadyAttr(null);
      return false;
    }
    ensureThemeTextures(mode);
    if (!isThemeReady(mode)) {
      setReadyAttr(null);
      return false;
    }

    // 原画分辨率 1344×756：上限 1.5x DPR 与 2048px 长边，兼顾锐利度并大幅降低集显像素填充与显存压力
    const rawDpr = Math.min(window.devicePixelRatio || 1, 1.5);
    const dimCap = Math.min(1, MAX_BACKING_DIM / Math.max(1, width * rawDpr, height * rawDpr));
    const effDpr = rawDpr * dimCap;
    const pw = Math.max(1, Math.round(width * effDpr));
    const ph = Math.max(1, Math.round(height * effDpr));
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
    }
    ctx.viewport(0, 0, pw, ph);
    ctx.clearColor(0, 0, 0, 0);
    ctx.clear(ctx.COLOR_BUFFER_BIT);

    const scale = Math.min(width / IMG_W, height / IMG_H);
    const ox = width - IMG_W * scale;
    const oy = height - IMG_H * scale;
    const amp = reduced ? 0 : 1;

    // 1. 静态底图走极简直通着色器（reduced 模式下全部图层均直通）
    bindProgram(ctx, baseProg, width, height, ox, oy, scale);
    if (mode === "kid-dark") {
      drawLayer(ctx, baseProg, "kidBase", 0, 0, 0, wind, 0);
      if (reduced) {
        drawLayer(ctx, baseProg, "kidJacket", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "kidHair", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "kidCapeUnder", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "kidCapeUpper", 0, 0, 0, wind, 0);
      } else {
        bindProgram(ctx, kidProg, width, height, ox, oy, scale);
        drawLayer(ctx, kidProg, "kidJacket", 1, 16, phase, wind, amp);
        drawLayer(ctx, kidProg, "kidHair", 2, 16, phase, wind, amp);
        drawLayer(ctx, kidProg, "kidCapeUnder", 31, 40, phase, wind, amp);
        drawLayer(ctx, kidProg, "kidCapeUpper", 32, 40, phase, wind, amp);
      }
    } else {
      drawLayer(ctx, baseProg, "haiBase", 0, 0, 0, wind, 0);
      if (reduced) {
        drawLayer(ctx, baseProg, "haiBranch", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiFlower", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiSkirt", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiCoat", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiHairInner", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiHairLocks", 0, 0, 0, wind, 0);
        drawLayer(ctx, baseProg, "haiHairWisps", 0, 0, 0, wind, 0);
      } else {
        bindProgram(ctx, haiProg, width, height, ox, oy, scale);
        drawLayer(ctx, haiProg, "haiBranch", 4, 28, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiFlower", 5, 16, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiSkirt", 61, 24, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiCoat", 62, 36, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiHairInner", 71, 24, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiHairLocks", 72, 28, phase, wind, amp);
        drawLayer(ctx, haiProg, "haiHairWisps", 73, 32, phase, wind, amp);
      }
    }

    if (ctx.isContextLost()) {
      contextLost = true;
      clearGlObjects();
      setReadyAttr(null);
      return false;
    }

    setReadyAttr(mode);
    return true;
  };

  const release = () => {
    setReadyAttr(null);
    if (!contextLost && (canvas.width !== 1 || canvas.height !== 1)) {
      canvas.width = 1;
      canvas.height = 1;
    }
  };

  const dispose = () => {
    disposed = true;
    setReadyAttr(null);
    canvas.removeEventListener("webglcontextlost", onContextLost);
    canvas.removeEventListener("webglcontextrestored", onContextRestored);
    if (gl && !gl.isContextLost()) {
      for (const tex of textures.values()) gl.deleteTexture(tex);
      if (quadBuf) gl.deleteBuffer(quadBuf);
      if (baseProg) gl.deleteProgram(baseProg.program);
      if (kidProg) gl.deleteProgram(kidProg.program);
      if (haiProg) gl.deleteProgram(haiProg.program);
    }
    clearGlObjects();
    images.clear();
    startedThemes.clear();
    gl = null;
  };

  return { render, release, dispose };
}
