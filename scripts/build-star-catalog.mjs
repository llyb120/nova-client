// 只在更新离线星表时运行 node scripts/build-star-catalog.mjs <d3-celestial 根目录>
// 数据版本、来源及许可见 public/sky-catalog-license.txt。构建和运行 Nova 均无需联网。
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const source = (file) => JSON.parse(readFileSync(join(process.argv[2], "data", file + ".json"), "utf8"));
const names = source("starnames");
const raw = source("stars.6").features;
const lines = source("constellations.lines").features;
const index = new Map(raw.map((s, i) => [String(s.geometry.coordinates), i]));
const ids = new Map(raw.map((s, i) => [s.id, i]));
const aliases = {
  11767: "北极星", 32349: "天狼星", 91262: "织女星", 97649: "牛郎星",
  54061: "天枢", 53910: "天璇", 58001: "天玑", 59774: "天权", 62956: "玉衡", 65378: "开阳", 67301: "摇光",
};
const simplified = {
  Aqr:"宝瓶座", Aql:"天鹰座", Ara:"天坛座", CVn:"猎犬座", Cen:"半人马座", Cet:"鲸鱼座", Cha:"蝘蜓座",
  Cir:"圆规座", Col:"天鸽座", Com:"后发座", Crv:"乌鸦座", Cyg:"天鹅座", Dor:"剑鱼座", Dra:"天龙座",
  Equ:"小马座", For:"天炉座", Gem:"双子座", Gru:"天鹤座", Hor:"时钟座", Hya:"长蛇座", Lac:"蝎虎座",
  Leo:"狮子座", LMi:"小狮座", Lyn:"天猫座", Mic:"显微镜座", Mus:"苍蝇座", Oct:"南极座", Ori:"猎户座",
  Peg:"飞马座", Phe:"凤凰座", Pic:"绘架座", Psc:"双鱼座", PsA:"南鱼座", Pyx:"罗盘座", Ret:"网罟座",
  Sgr:"人马座", Sco:"天蝎座", Sex:"六分仪座", Tel:"望远镜座", Tuc:"杜鹃座", Vir:"处女座", Vol:"飞鱼座",
};
const labels = new Map(source("constellations").features.map(({id, properties}) =>
  [id, simplified[id] ?? properties.zh]));
const rounded = n => Math.round(n * 1000) / 1000;
const stars = raw.map(({id, properties: {mag, bv}, geometry: {coordinates: [lon, dec]}}) => {
  const n = names[id];
  const name = aliases[id] ?? n?.zh?.split(" ")[0];
  const out = [rounded(lon), rounded(dec), mag, bv ? Math.round(Number(bv) * 10) : 0];
  if (name && /^[\u3400-\u9fff]{1,7}$/.test(name)) out.push(name);
  return out;
});
// 连线表中两对双星的系统坐标与亮分量相差不足 0.01°。变星刍藁增二不在六等星表内，只作折点。
index.set("-146.6341,51.7879", ids.get(69483));
index.set("131.6666,28.7651", ids.get(43103));
index.set("34.8366,-2.9776", stars.length);
stars.push([34.837, -2.978, null, 0]);

const figures = lines.map(({id, properties: {rank}, geometry}) => {
  const paths = geometry.coordinates.map(path => path.map(point => {
    const i = index.get(String(point));
    if (i == null) throw Error(id + " missing star " + point);
    return i;
  }));
  return { id, name: labels.get(id), rank: Number(rank), paths };
});
const rows = entries => entries.map(row => JSON.stringify(row)).join(",\n");
writeFileSync(new URL("../src/canvasTranscript/skyCatalog.json", import.meta.url),
  '{"stars":[\n' + rows(stars) + '\n],"figures":[\n' + rows(figures) + '\n]}\n');
