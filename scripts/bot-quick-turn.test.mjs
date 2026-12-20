import test from "node:test";
import assert from "node:assert/strict";
import {forbidsDelegation,explicitDriveRoot,literalDriveListing} from "../src/bots/quickTurn.ts";
test("limits cannot override a user's explicit no-handoff instruction",()=>{
  for(const s of ["看一眼，不要委派","不要创建工作会话","别开新会话","不要创建 Nova 工作会话","do not delegate"])
    assert.equal(forbidsDelegation(s),true,s);
  for(const s of ["给我文件大小","README 是不是在这儿","查询项目分支","hello"])
    assert.equal(forbidsDelegation(s),false,s);
});

test("explicit disk grant is not a general prompt classifier",()=>{
  assert.deepEqual(explicitDriveRoot("看看 D 盘的一级目录"),{drive:"D",only:"all"});
  for(const text of ["不要查 D 盘目录","假如我让你查 D 盘目录", "查 D 盘目录再删临时文件", "ls D:\\\\"+"private", "ls \\\\\\\\server\\\\share", "看下配置文件第 3 行", "这个文件多大"])
    assert.equal(explicitDriveRoot(text),undefined,text);
});
test("disk filenames remain literal",()=>{
  assert.ok(literalDriveListing("D","[文件] "+"\x60".repeat(4)).includes("\x60".repeat(5)+"text"));
});
