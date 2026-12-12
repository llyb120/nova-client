import type { SteinsTheme } from "./themes";

// 每小节依次为低音和两条旋律。0 是休止，世界线变化时只调整声部增益。
const score = [
  [[50,57,65], [74,76,77,81,79,77], [62,0,65,69,0,65]],
  [[46,53,62], [76,74,72,74,0,69], [58,0,62,65,67,65]],
  [[43,50,58], [70,72,74,77,76,74], [55,58,62,0,65,62]],
  [[45,52,61], [73,0,69,76,0,0], [57,61,64,67,64,61]],
  [[50,57,65], [74,0,76,77,81,84], [62,65,69,0,67,65]],
  [[48,55,64], [83,0,79,76,0,72], [60,64,67,0,64,60]],
  [[46,53,62], [74,77,81,79,77,74], [58,62,65,67,0,65]],
  [[45,52,61], [73,0,76,81,0,0], [57,61,64,69,67,64]],
  [[41,48,57], [77,0,81,84,81,77], [65,0,64,60,0,57]],
  [[43,50,58], [79,0,82,86,82,79], [67,0,65,62,0,58]],
  [[45,52,60], [81,79,77,76,0,72], [69,72,69,67,64,60]],
  [[46,53,62], [74,0,77,81,0,0], [65,62,58,62,65,69]],
  [[43,50,58], [79,82,81,79,77,74], [67,62,58,0,62,65]],
  [[45,52,61], [73,76,79,81,79,76], [69,67,64,61,64,67]],
  [[50,57,65], [77,76,74,69,0,65], [65,64,62,0,57,0]],
  [[38,45,53], [62,0,0,0,0,0], [50,0,0,0,0,0]],
];

function pianoSample(ctx: AudioContext, note: number) {
  const freq = 440 * 2 ** ((note - 69) / 12);
  const rate = 24000;
  const buffer = ctx.createBuffer(1, rate * 2.85, rate);
  const data = buffer.getChannelData(0);
  for (let i = 0; i < data.length; i++) {
    const t = i / rate;
    const phase = 2 * Math.PI * freq * t;
    const envelope = Math.min(1, t * 145) * Math.exp(-t * (1.47 + freq / 1700)) * Math.min(1, (data.length - i) / 4500);
    const harmonics = .17 * Math.sin(phase * 2.001) + .085 * Math.sin(phase * 3.003) + .05 * Math.sin(phase * 5.01);
    data[i] = envelope * (.48 * Math.sin(phase) + .24 * Math.sin(phase * 1.0016) + Math.exp(-2.2 * t) * harmonics);
  }
  return buffer;
}

/** 首次点击播放时创建。只合成用到的音符，离开首页释放采样和音频设备。 */
export function createDuet(onError: () => void, onSounding: (active: boolean) => void) {
  const ctx = new AudioContext();
  const notes = new Map<number, AudioBuffer>();
  const master = ctx.createGain();
  master.gain.value = .56;
  master.connect(ctx.destination);
  const voices = [ctx.createGain(), ctx.createGain()];
  voices.forEach(voice => voice.connect(master));
  const echo = ctx.createDelay();
  const wet = ctx.createGain();
  echo.delayTime.value = .307;
  wet.gain.value = .155;
  master.connect(echo).connect(wet).connect(ctx.destination);
  wet.connect(echo);

  let beat = 0;
  let nextTime = ctx.currentTime + .08;
  let timer: number | undefined;
  let playing = false;
  let disposed = false;

  function piano(note: number, when: number, volume: number, bus: GainNode) {
    if (!note) return;
    if (!notes.has(note)) notes.set(note, pianoSample(ctx, note));
    const source = ctx.createBufferSource();
    const gain = ctx.createGain();
    source.buffer = notes.get(note)!;
    gain.gain.value = volume;
    source.connect(gain).connect(bus);
    source.start(when);
  }

  function schedule() {
    if (nextTime < ctx.currentTime - .12) nextTime = ctx.currentTime + .04;
    while (nextTime < ctx.currentTime + .32) {
      const [bass, first, second] = score[Math.floor(beat / 6)];
      const i = beat % 6;
      const time = nextTime + (i % 3 === 2 ? .014 : 0);
      piano(bass[[0,1,2,1,2,1][i]], time, i === 0 ? .18 : .073, master);
      piano(first[i], time + .011, i % 3 === 0 ? .21 : .15, voices[0]);
      piano(second[i], time + .024, i % 3 === 0 ? .22 : .16, voices[1]);
      beat = (beat + 1) % (score.length * 6);
      nextTime += beat > 86 ? .425 : .343;
    }
  }

  function sync() {
    window.clearInterval(timer);
    if (!playing || document.hidden) {
      onSounding(false);
      void ctx.suspend().catch(() => {});
      return;
    }
    void ctx.resume().then(() => {
      if (disposed || !playing || document.hidden) return;
      schedule();
      onSounding(true);
      window.clearInterval(timer);
      timer = window.setInterval(schedule, 160);
    }).catch(() => { if (!disposed) onError(); });
  }

  document.addEventListener("visibilitychange", sync);
  return {
    mix(theme: SteinsTheme) {
      const levels = theme === "steins-gate" ? [.75, .79] : theme === "steins-alpha" ? [.96, .13] : [.2, 1];
      voices.forEach((voice, i) => voice.gain.setTargetAtTime(levels[i], ctx.currentTime, .17));
    },
    play(enabled: boolean) {
      playing = enabled;
      sync();
    },
    dispose() {
      disposed = true;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", sync);
      void ctx.close().catch(() => {});
    },
  };
}
