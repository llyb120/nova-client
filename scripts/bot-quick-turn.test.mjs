import test from "node:test";
import assert from "node:assert/strict";
import {driveLookup,clearLongWork,forbidsDelegation,formatDriveListing} from "../src/bots/quickTurn.ts";
test("a literal drive listing is not an embedded instruction",()=>{
  for(const text of ["查D盘目录","能帮我看看d盘根目录吗","list contents of D:\\","ls D:\\"])
    assert.deepEqual(driveLookup(text),{drive:"D",only:"all"},text);
  assert.equal(driveLookup("看看d盘都有哪些一级文件").only,"files");
  for(const text of ["不要查D盘目录","假如我让你查D盘目录","查D盘目录再删临时文件","ls D:\\foo","ls \\\\?\\D:\\","先说说怎么查D盘目录","ls D:; echo test"])
    assert.equal(driveLookup(text),undefined,text);
});
test("only self-contained, explicit work skips the conversational brain",()=>{
  for(const s of ["递归扫描D盘所有文件","请帮我修复登录崩溃","please run the full test suite"])assert.equal(clearLongWork(s),true,s);
  for(const s of ["不要部署","为什么要修复","修复这个","修复是什么意思","递归扫描是否会很慢","你好","修复登录，不要另开会话"])assert.equal(clearLongWork(s),false,s);
  for(const s of ["看一眼，不要委派","不要创建工作会话","别开新会话"]) assert.equal(forbidsDelegation(s),true,s);
});
test("filenames cannot terminate their display fence",()=>{
  const raw="inline [link](https://example.test)\n````\n**fake**";
  assert.equal(formatDriveListing("D",raw),'D:\\ 的一级内容：\n`````text\n'+raw+'\n`````');
});
