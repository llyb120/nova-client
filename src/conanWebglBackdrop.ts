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
 * - 零 CPU 像素遍历，原生 HiDPI 硬件双线性采样，锁满显示器原生 VSync（60/120/144Hz）；
 * - 基德：双层 3D 披风错层翻卷（上层月光白帆覆盖下层钢蓝暗面折摆）+ 不可伸长布料定长内缩 + 碎发与西装下摆联动；
 * - 灰原哀：三层 Live2D 分离短发（内层主体卷发 / 外层飘逸发束 / 凌空飞丝）+ 白大褂与百褶裙独立开合 + 雪枝与瓶花纯定长弧摆；
 * - 懒加载策略：仅在切入对应主题时才初始化 WebGL 上下文并按主题加载纹理，切走立即释放画布缓冲；若环境不支持 WebGL 则无痕回退至静态背景层。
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

const FS_SRC = `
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

  // Mode 0: 静态修补底图（满月、尖塔、阳台栏杆、棱镜与人物站姿绝对锐利静止）
  if (uMode == 0 || uAmp < 0.001) {
    gl_FragColor = sampleArt(p);
    return;
  }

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
    float flex = pow(u, 1.25) * (0.42 + 0.58 * brimDist);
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
    float botEdge = mix(248.0, 326.0, pow(clamp((p.x - 1055.0) / 285.0, 0.0, 1.0), 1.08));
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
    float cowlFlex = pow(cowlV, 1.12) * cowlU * 0.28;

    float u = clamp((p.x - 1016.0) / 328.0, 0.0, 1.0);
    float wingFlex = smoothstep(0.0, 0.07, u) * (0.30 * u + 0.70 * u * u);
    float flex = max(cowlFlex, wingFlex) * claspGuard;

    float uWing = clamp((p.x - 1058.0) / 270.0, 0.0, 1.0);
    float topEdge = mix(190.0, 52.0, pow(uWing, 0.90));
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

  // Mode 4: 灰原哀右上雪枝冬花（定长木质悬臂弧摆）
  if (uMode == 4) {
    vec2 anchor = vec2(1344.0, 96.0);
    float u = clamp((1344.0 - p.x) / 290.0, 0.0, 1.0);
    float flex = pow(u, 1.38);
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
    float flex = pow(hFrac, 1.12);
    float gust = uWind - 0.34;
    float theta = flex * (-gust * 0.055 + sin(uPhase * 0.92 + 0.5) * (0.028 + uWind * 0.022)) * uAmp;
    gl_FragColor = sampleArt(rotAround(p, pivot, theta));
    return;
  }

  // Mode 61: 灰原哀下层深色百褶裙（独立较轻布料惯性）
  if (uMode == 61) {
    vec2 pivot = vec2(902.0, 530.0);
    float v = clamp((p.y - 548.0) / 184.0, 0.0, 1.0);
    float flex = pow(v, 1.15);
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
    float flex = pow(v, 1.16) * (0.44 + 0.78 * tailBoost + rightHemBoost);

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
      float flex = pow(dist, 1.12);
      float ph = uPhase * 1.26 + 0.45 - dist * 1.2;
      float theta = flex * (gust * 0.095 + sin(ph) * (0.052 + uWind * 0.036)) * uAmp;
      src = rotAround(p, rootL, theta);
    } else {
      vec2 rootR = vec2(976.0, 152.0);
      float dist = clamp(length(p - rootR) / 34.0, 0.0, 1.0);
      float flex = pow(dist, 1.05);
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

interface Uniforms {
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
  let program: WebGLProgram | null = null;
  let quadBuf: WebGLBuffer | null = null;
  let uniforms: Uniforms | null = null;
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

  const uploadTexture = (ctx: WebGLRenderingContext, key: LayerKey, img: HTMLImageElement) => {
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

  const initGL = (): WebGLRenderingContext | null => {
    if (disposed || glFailed) return null;
    if (gl && !gl.isContextLost()) return gl;
    let ctx: WebGLRenderingContext | null = null;
    try {
      ctx = canvas.getContext("webgl", {
        alpha: true,
        premultipliedAlpha: true,
        antialias: false,
        depth: false,
        stencil: false,
        powerPreference: "high-performance",
      });
    } catch {
      glFailed = true;
      return null;
    }
    if (!ctx) {
      glFailed = true;
      return null;
    }

    const vs = compileShader(ctx, ctx.VERTEX_SHADER, VS_SRC);
    const fs = compileShader(ctx, ctx.FRAGMENT_SHADER, FS_SRC);
    if (!vs || !fs) {
      if (vs) ctx.deleteShader(vs);
      if (fs) ctx.deleteShader(fs);
      glFailed = true;
      return null;
    }

    const prog = ctx.createProgram();
    if (!prog) {
      ctx.deleteShader(vs);
      ctx.deleteShader(fs);
      glFailed = true;
      return null;
    }
    ctx.attachShader(prog, vs);
    ctx.attachShader(prog, fs);
    ctx.linkProgram(prog);
    ctx.deleteShader(vs);
    ctx.deleteShader(fs);
    if (!ctx.getProgramParameter(prog, ctx.LINK_STATUS)) {
      ctx.deleteProgram(prog);
      glFailed = true;
      return null;
    }

    const buf = ctx.createBuffer();
    if (!buf) {
      ctx.deleteProgram(prog);
      glFailed = true;
      return null;
    }
    ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
    ctx.bufferData(ctx.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1, 1]), ctx.STATIC_DRAW);

    const aPos = ctx.getAttribLocation(prog, "aPos");
    ctx.useProgram(prog);
    ctx.enableVertexAttribArray(aPos);
    ctx.vertexAttribPointer(aPos, 2, ctx.FLOAT, false, 0, 0);
    ctx.enable(ctx.BLEND);
    ctx.blendFunc(ctx.ONE, ctx.ONE_MINUS_SRC_ALPHA);

    const u: Uniforms = {
      viewport: ctx.getUniformLocation(prog, "uViewport"),
      quadArt: ctx.getUniformLocation(prog, "uQuadArt"),
      layout: ctx.getUniformLocation(prog, "uLayout"),
      tex: ctx.getUniformLocation(prog, "uTex"),
      texArt: ctx.getUniformLocation(prog, "uTexArt"),
      mode: ctx.getUniformLocation(prog, "uMode"),
      phase: ctx.getUniformLocation(prog, "uPhase"),
      wind: ctx.getUniformLocation(prog, "uWind"),
      amp: ctx.getUniformLocation(prog, "uAmp"),
    };
    ctx.uniform1i(u.tex, 0);

    gl = ctx;
    program = prog;
    quadBuf = buf;
    uniforms = u;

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
        if (disposed) return;
        const ctx = initGL();
        if (!ctx) return;
        uploadTexture(ctx, key, im);
        if (isThemeReady(mode)) {
          onThemeReady?.(mode);
        }
      };
      im.src = LAYER_URLS[key];
      images.set(key, im);
    }
  };

  const drawLayer = (
    ctx: WebGLRenderingContext,
    u: Uniforms,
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
    ctx.uniform4f(u.texArt, x0, y0, rw, rh);
    ctx.uniform4f(u.quadArt, x0 - pad, y0 - pad, rw + pad * 2, rh + pad * 2);
    ctx.uniform1i(u.mode, shaderMode);
    ctx.uniform1f(u.phase, phase);
    ctx.uniform1f(u.wind, wind);
    ctx.uniform1f(u.amp, amp);
    ctx.drawArrays(ctx.TRIANGLES, 0, 6);
  };

  const onContextLost = (ev: Event) => {
    ev.preventDefault();
    textures.clear();
    program = null;
    quadBuf = null;
    uniforms = null;
    setReadyAttr(null);
  };

  const onContextRestored = () => {
    if (disposed) return;
    glFailed = false;
    gl = null;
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
    if (disposed || width <= 0 || height <= 0) return false;
    const ctx = initGL();
    if (!ctx || !program || !uniforms) {
      setReadyAttr(null);
      return false;
    }
    ensureThemeTextures(mode);
    if (!isThemeReady(mode)) {
      setReadyAttr(null);
      return false;
    }

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const pw = Math.max(1, Math.round(width * dpr));
    const ph = Math.max(1, Math.round(height * dpr));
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

    ctx.useProgram(program);
    ctx.uniform2f(uniforms.viewport, width, height);
    ctx.uniform3f(uniforms.layout, ox, oy, scale);

    if (mode === "kid-dark") {
      drawLayer(ctx, uniforms, "kidBase", 0, 0, 0, wind, amp);
      drawLayer(ctx, uniforms, "kidJacket", 1, 16, phase, wind, amp);
      drawLayer(ctx, uniforms, "kidHair", 2, 16, phase, wind, amp);
      drawLayer(ctx, uniforms, "kidCapeUnder", 31, 40, phase, wind, amp);
      drawLayer(ctx, uniforms, "kidCapeUpper", 32, 40, phase, wind, amp);
    } else {
      drawLayer(ctx, uniforms, "haiBase", 0, 0, 0, wind, amp);
      drawLayer(ctx, uniforms, "haiBranch", 4, 28, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiFlower", 5, 16, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiSkirt", 61, 24, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiCoat", 62, 36, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiHairInner", 71, 24, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiHairLocks", 72, 28, phase, wind, amp);
      drawLayer(ctx, uniforms, "haiHairWisps", 73, 32, phase, wind, amp);
    }

    setReadyAttr(mode);
    return true;
  };

  const release = () => {
    setReadyAttr(null);
    if (canvas.width !== 1 || canvas.height !== 1) {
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
      if (program) gl.deleteProgram(program);
    }
    textures.clear();
    images.clear();
    startedThemes.clear();
    program = null;
    quadBuf = null;
    uniforms = null;
    gl = null;
  };

  return { render, release, dispose };
}
