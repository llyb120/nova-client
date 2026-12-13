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

/** 两套主题共享原画坐标系和静态网格，WebGL 不可用时由 CSS 原画兜底。 */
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

const MODES: Record<LayerKey, number> = {
  kidBase: 0, kidJacket: 1, kidHair: 2, kidCapeUnder: 31, kidCapeUpper: 32,
  haiBase: 0, haiBranch: 4, haiFlower: 5, haiSkirt: 61, haiCoat: 62,
  haiHairInner: 71, haiHairLocks: 72, haiHairWisps: 73,
};

// 所有动画层共享一张规则网格。纹理坐标不变，只移动顶点，细线随原画一起弯曲。
// 相邻层使用相同的网格与接缝位移，避免分层边缘在阵风中露底。
const COLS = 48;
const ROWS = 36;

function createMesh() {
  // 前四个顶点供底图和减弱动态模式直接绘制。
  const vertices = [0, 0, 1, 0, 0, 1, 1, 1];
  const indices: number[] = [];
  for (let y = 0; y <= ROWS; y++) {
    for (let x = 0; x <= COLS; x++) {
      vertices.push(x / COLS, y / ROWS);
      if (x === COLS || y === ROWS) continue;
      const a = 4 + y * (COLS + 1) + x;
      const b = a + COLS + 1;
      indices.push(a, b, a + 1, a + 1, b, b + 1);
    }
  }
  return { vertices: new Float32Array(vertices), indices: new Uint16Array(indices) };
}

const VS_COMMON = `
attribute vec2 aPos;
uniform vec4 uRect;
uniform vec4 uClip;
varying mediump vec2 vUV;

void project(vec2 p) {
  vUV = aPos;
  gl_Position = vec4(p * uClip.xy + uClip.zw, 0.0, 1.0);
}
`;

const VS_BASE = `
${VS_COMMON}
void main() {
  project(uRect.xy + aPos * uRect.zw);
}
`;

const FS_BASE = `
precision mediump float;
uniform sampler2D uTex;
varying mediump vec2 vUV;
void main() {
  gl_FragColor = texture2D(uTex, vUV);
}
`;

const FS_MOTION = `
precision mediump float;
uniform sampler2D uTex;
varying mediump vec2 vUV;
varying mediump vec4 vLight;

void main() {
  vec4 c = texture2D(uTex, vUV);
  // 在预乘空间调节亮部，保留线稿、透明边缘与水彩底色。
  float ink = smoothstep(0.18, 0.54, dot(c.rgb, vec3(0.299, 0.587, 0.114)));
  gl_FragColor = vec4(min(c.rgb * (1.0 + ink * vLight.rgb), vec3(c.a)), c.a) * vLight.a;
}
`;

const VS_MOTION = `
${VS_COMMON}
uniform int uMode;
uniform float uPhase;
uniform float uWind;
uniform float uWindRate;
varying mediump vec4 vLight;

// 按传播时间近似稍早的风力。轻的发梢先响应，厚衣料与披风背面随后回落。
float breeze(float delay) {
  return clamp(uWind - uWindRate * delay, 0.10, 1.55);
}

vec2 bend(vec2 p, vec2 root, float angle) {
  vec2 r = p - root;
  return root + r * cos(angle) + vec2(-r.y, r.x) * sin(angle);
}
`;

// 基德的风向朝右。帽檐、肩扣、西装腰线分别固定，避免牵动头颈和手臂。
const VS_KID = `
${VS_MOTION}

vec2 jacket(vec2 p) {
  float v = smoothstep(330.0, 391.0, p.y);
  float split = smoothstep(1009.0, 1031.0, p.x);
  float w = breeze(0.22 + 0.28 * v);
  float ph = uPhase - 0.6 - v * 0.85 - split * 0.52;
  float flutter = sin(1.93 * ph + p.x * 0.063);
  float swing = (w - 0.32) * 0.036 + (sin(ph) + 0.21 * flutter) * (0.014 + 0.022 * w);
  vLight.rgb = vec3(0.022, 0.026, 0.030) * v * cos(ph);
  return bend(p, vec2(mix(990.0, 1020.0, split), 326.0), -v * swing);
}

vec2 hair(vec2 p) {
  float edge = smoothstep(980.0, 1021.0, p.x);
  float tip = smoothstep(0.0, 14.0, p.y - (154.0 - (p.x - 968.0) * 0.36));
  float flex = edge * tip;
  float w = breeze(0.06);
  float ph = uPhase * 1.32 - edge * 1.22 - tip * 0.55;
  float flick = sin(ph * 1.85 + (p.y - 145.0) * 0.29);
  float lift = (w - 0.30) * 0.044 + (0.023 + w * 0.033) * (sin(ph) + 0.28 * flick);
  return bend(p, vec2(971.0, 151.0), -flex * lift);
}

vec2 cape(vec2 p, bool under) {
  float s = clamp((p.x - 1018.0) / 326.0, 0.0, 1.0);
  float pin = smoothstep(193.0, 244.0, p.y) * smoothstep(957.0, 1030.0, p.x);
  float span = s * (0.54 + 0.46 * s);
  float flex = mix(span, 1.0, 0.18 * pin);
  // 披肩下缘在月面上方，两片布在折线处共用同一波形，越靠近下摆越滞后。
  float fold = mix(250.0, 187.0, smoothstep(1050.0, 1250.0, p.x));
  float back = under ? smoothstep(fold + 3.0, fold + 93.0, p.y) : 0.0;
  float crest = 1.0 - smoothstep(60.0, 184.0, p.y);
  float w = breeze(0.12 + 0.42 * s + 0.24 * back);
  float ph = uPhase - 3.65 * s - back * 0.83 + crest * 0.48 - pin * 0.32;
  float ripple = uPhase * 1.79 - s * 7.85 - back * 1.34 + crest * 0.96;
  float curl = uPhase * 2.43 - s * 11.8 + p.y * 0.021;
  float edge = smoothstep(0.35, 1.0, s);
  float wave = sin(ph) + 0.25 * sin(ripple) + edge * (0.05 + 0.09 * w) * sin(curl);
  float amp = flex * (4.5 + 8.6 * w) * (1.0 + 0.20 * back);
  float dy = amp * wave - flex * (w - 0.34) * 10.5;
  // 布面倾斜时收短水平投影，最右侧出画的布边保持贴边。
  float slope = amp * (3.65 * cos(ph) + 1.96 * cos(ripple)) / 326.0;
  float dx = (flex * (3.6 * (w - 0.34) + 1.6 * cos(ripple)) - 112.0 * slope * slope)
             * (1.0 - smoothstep(1314.0, 1344.0, p.x));
  float light = (cos(ph) + 0.32 * cos(ripple)) * flex * (0.043 + 0.035 * w);
  vLight.rgb = vec3(0.84, 0.94, 1.12) * (light - back * 0.022 * sin(ph));
  return p + vec2(dx, dy);
}

void main() {
  vec2 p = uRect.xy + aPos * uRect.zw;
  vLight = vec4(0.0, 0.0, 0.0, 1.0);
  if (uMode == 1) p = jacket(p);
  else if (uMode == 2) p = hair(p);
  else p = cape(p, uMode == 31);
  project(p);
}
`;

// 灰原哀的风从画面右侧吹来，根部共用位移，只有飘离轮廓的部分增加独立摆动。
const VS_HAI = `
${VS_MOTION}

vec2 hair(vec2 p) {
  float left = 1.0 - smoothstep(812.0, 876.0, p.x);
  float right = smoothstep(956.0, 991.0, p.x);
  float side = left + right;
  float v = smoothstep(137.0, 262.0, p.y);
  float w = breeze(0.16 + 0.14 * v);
  float ph = uPhase - 0.62 - (1004.0 - p.x) * 0.006 - v * 0.94;
  float sway = (w - 0.33) * 0.028 + (0.009 + 0.016 * w) * sin(ph);
  // 耳边和领口与静态底图相接，减小内层在该处的摆幅。
  vec2 q = bend(p, vec2(908.0, 132.0), sway * v * (0.54 + 0.46 * side));
  float light = v * 0.021 * cos(ph);
  if (uMode != 71) {
    float tips = side * smoothstep(142.0, 237.0, p.y);
    float ph2 = uPhase * 1.13 - 0.72 * left - v * 1.46;
    float flick = sin(2.08 * ph2 + p.x * 0.095 + p.y * 0.042);
    float wind = breeze(0.09 + 0.10 * v);
    float sweep = (wind - 0.30) * 0.052 + (0.021 + 0.037 * wind) * (sin(ph2) + 0.24 * flick);
    vec2 pivot = vec2(mix(875.0, 956.0, smoothstep(880.0, 940.0, p.x)), 151.0);
    q = bend(q, pivot, tips * sweep);
    q.y -= tips * (0.7 + 2.3 * left) * (wind - 0.30);
    light += tips * 0.033 * cos(ph2);
  }
  if (uMode == 73) {
    bool rear = p.x < 900.0;
    vec2 root = rear ? vec2(862.0, 146.0) : vec2(976.0, 152.0);
    float d = clamp(length(p - root) / (rear ? 69.0 : 30.0), 0.0, 1.0);
    float ph3 = uPhase * 1.48 + (rear ? 0.4 : 1.35) - d * 1.82;
    float flutter = sin(ph3) + 0.26 * sin(1.93 * ph3 - d);
    float angle = (0.048 + 0.051 * uWind) * flutter + 0.092 * (uWind - 0.34);
    q = bend(q, root, (rear ? 1.0 : -1.0) * d * angle);
  }
  vLight.rgb = light * vec3(1.15, 1.02, 0.84);
  return q;
}

vec2 hem(vec2 p, bool skirt) {
  float tail = 1.0 - smoothstep(729.0, 891.0, p.x);
  float across = clamp((1054.0 - p.x) / 338.0, 0.0, 1.0);
  float waist = mix(483.0, 577.0, smoothstep(861.0, 963.0, p.x));
  float v = clamp((p.y - waist) / (711.0 - waist), 0.0, 1.0);
  float flex = v * v * (2.0 - v);
  float w = breeze(0.23 + 0.31 * v + 0.18 * across);
  float ph = uPhase * 0.89 - 0.42 - 2.12 * across - 0.94 * v;
  float fold = uPhase * 1.64 - 4.8 * across - 1.58 * v;
  float wave = sin(ph) + 0.23 * sin(fold);
  float angle = flex * (0.55 + 0.76 * tail) * ((w - 0.32) * 0.055 + (0.016 + 0.029 * w) * wave);
  vec2 pivot = vec2(mix(863.0, 938.0, smoothstep(783.0, 980.0, p.x)), waist);
  vec2 q = bend(p, pivot, angle);
  float light = flex * (0.032 * cos(ph) + 0.012 * cos(fold));
  if (skirt) {
    // 裙摆从大褂下方露出后才产生相对位移，开衩顶部保持贴合。
    float freeHem = smoothstep(620.0, 733.0, p.y) * smoothstep(793.0, 840.0, p.x);
    float pleat = uPhase * 1.24 - across * 3.35 - 1.2 * freeHem;
    float ripple = sin(pleat * 1.72 + p.x * 0.085);
    q.x -= freeHem * (1.55 + w * 2.6) * (sin(pleat) + 0.22 * ripple);
    q.y += freeHem * (1.2 * cos(pleat) + 0.52 * ripple);
    light += freeHem * 0.023 * cos(pleat);
  } else {
    // 大褂切片底部残留了一小段裙边描线，淡掉它以免和独立裙摆形成重影。
    vLight.a = 1.0 - smoothstep(679.0, 689.0, p.y) * (1.0 - smoothstep(842.0, 861.0, p.x));
    float lift = tail * flex;
    q.y -= lift * ((w - 0.30) * 5.8 + (1.6 + 2.4 * w) * sin(fold));
  }
  vLight.rgb = vec3(1.06, 1.02, 0.93) * light;
  return q;
}

void main() {
  vec2 p = uRect.xy + aPos * uRect.zw;
  vLight = vec4(0.0, 0.0, 0.0, 1.0);
  if (uMode == 4) {
    float u = clamp((1344.0 - p.x) / 290.0, 0.0, 1.0);
    float angle = -(uWind - 0.34) * 0.036 + sin(uPhase * 0.66 - u * 1.45) * (0.016 + uWind * 0.012);
    p = bend(p, vec2(1344.0, 96.0), pow(u, 1.38) * angle);
  } else if (uMode == 5) {
    float v = clamp((376.0 - p.y) / 76.0, 0.0, 1.0);
    float angle = -(uWind - 0.34) * 0.055 + sin(uPhase * 0.92 + 0.5) * (0.028 + uWind * 0.022);
    p = bend(p, vec2(1174.0, 376.0), pow(v, 1.12) * angle);
  } else if (uMode < 70) {
    p = hem(p, uMode == 61);
  } else {
    p = hair(p);
  }
  project(p);
}
`;

interface ProgramBundle {
  program: WebGLProgram;
  aPos: number;
  rect: WebGLUniformLocation | null;
  clip: WebGLUniformLocation | null;
  mode: WebGLUniformLocation | null;
  phase: WebGLUniformLocation | null;
  wind: WebGLUniformLocation | null;
  windRate: WebGLUniformLocation | null;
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
    windRate?: number,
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
  let vertexBuf: WebGLBuffer | null = null;
  let indexBuf: WebGLBuffer | null = null;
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

  const linkProgram = (ctx: WebGLRenderingContext, vsSrc: string, fsSrc: string): ProgramBundle | null => {
    const vs = compileShader(ctx, ctx.VERTEX_SHADER, vsSrc);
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
      rect: ctx.getUniformLocation(prog, "uRect"),
      clip: ctx.getUniformLocation(prog, "uClip"),
      mode: ctx.getUniformLocation(prog, "uMode"),
      phase: ctx.getUniformLocation(prog, "uPhase"),
      wind: ctx.getUniformLocation(prog, "uWind"),
      windRate: ctx.getUniformLocation(prog, "uWindRate"),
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
    vertexBuf = null;
    indexBuf = null;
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
      if (baseProg && kidProg && haiProg && vertexBuf && indexBuf) return gl;
    }

    let ctx: WebGLRenderingContext | null = null;
    try {
      ctx = canvas.getContext("webgl", {
        alpha: true,
        premultipliedAlpha: true,
        antialias: false,
        depth: false,
        stencil: false,
        // 保留已绘制的帧缓冲，窗口拖动期间暂停 rAF 时仍平滑拉伸上一帧而不闪空。
        preserveDrawingBuffer: true,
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

    const bProg = linkProgram(ctx, VS_BASE, FS_BASE);
    const kProg = bProg ? linkProgram(ctx, VS_KID, FS_MOTION) : null;
    const hProg = kProg ? linkProgram(ctx, VS_HAI, FS_MOTION) : null;
    const buf = hProg ? ctx.createBuffer() : null;
    const elements = buf ? ctx.createBuffer() : null;
    if (!bProg || !kProg || !hProg || !buf || !elements) {
      if (bProg) ctx.deleteProgram(bProg.program);
      if (kProg) ctx.deleteProgram(kProg.program);
      if (hProg) ctx.deleteProgram(hProg.program);
      if (buf) ctx.deleteBuffer(buf);
      if (elements) ctx.deleteBuffer(elements);
      if (ctx.isContextLost()) {
        contextLost = true;
        clearGlObjects();
        setReadyAttr(null);
      } else {
        glFailed = true;
      }
      return null;
    }

    const mesh = createMesh();
    ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
    ctx.bufferData(ctx.ARRAY_BUFFER, mesh.vertices, ctx.STATIC_DRAW);
    ctx.bindBuffer(ctx.ELEMENT_ARRAY_BUFFER, elements);
    ctx.bufferData(ctx.ELEMENT_ARRAY_BUFFER, mesh.indices, ctx.STATIC_DRAW);
    ctx.enable(ctx.BLEND);
    ctx.blendFunc(ctx.ONE, ctx.ONE_MINUS_SRC_ALPHA);

    gl = ctx;
    baseProg = bProg;
    kidProg = kProg;
    haiProg = hProg;
    vertexBuf = buf;
    indexBuf = elements;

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
    windRate = 0,
  ): boolean => {
    if (disposed || contextLost || width <= 0 || height <= 0) {
      setReadyAttr(null);
      return false;
    }
    const ctx = initGL();
    if (!ctx || !baseProg || !kidProg || !haiProg || !vertexBuf || !indexBuf || ctx.isContextLost()) {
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
    const motion = mode === "kid-dark" ? kidProg : haiProg;
    let current: ProgramBundle | null = null;
    ctx.bindBuffer(ctx.ARRAY_BUFFER, vertexBuf);
    ctx.bindBuffer(ctx.ELEMENT_ARRAY_BUFFER, indexBuf);
    for (const key of THEME_KEYS[mode]) {
      const layer = reduced ? 0 : MODES[key];
      const bundle = layer === 0 ? baseProg : motion;
      if (current !== bundle) {
        current = bundle;
        ctx.useProgram(bundle.program);
        ctx.enableVertexAttribArray(bundle.aPos);
        ctx.vertexAttribPointer(bundle.aPos, 2, ctx.FLOAT, false, 0, 0);
        ctx.uniform4f(bundle.clip, 2 * scale / width, -2 * scale / height, 2 * ox / width - 1, 1 - 2 * oy / height);
        if (layer !== 0) {
          ctx.uniform1f(bundle.phase, phase);
          ctx.uniform1f(bundle.wind, wind);
          ctx.uniform1f(bundle.windRate, windRate);
        }
      }
      ctx.bindTexture(ctx.TEXTURE_2D, textures.get(key)!);
      ctx.uniform4f(bundle.rect, ...LAYER_RECTS[key]);
      if (layer === 0) {
        ctx.drawArrays(ctx.TRIANGLE_STRIP, 0, 4);
      } else {
        ctx.uniform1i(bundle.mode, layer);
        ctx.drawElements(ctx.TRIANGLES, COLS * ROWS * 6, ctx.UNSIGNED_SHORT, 0);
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
      if (vertexBuf) gl.deleteBuffer(vertexBuf);
      if (indexBuf) gl.deleteBuffer(indexBuf);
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
