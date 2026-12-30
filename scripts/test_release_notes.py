"""Real Git merge histories, synthetic GitHub metadata; never publish or use credentials."""
import copy
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import release_notes as notes


class API:
    repo = 'fixture/nova'
    def __init__(self):
        self.rows=[]; self.tags={}; self.prs={}; self.manifests={}; self.closed={}; self.closed_complete=True; self.pull_errors=set()
    def releases(self): return list(self.rows)
    def tag_commit(self, tag): return self.tags[tag]
    def pulls(self, sha):
        if sha in self.pull_errors: raise TimeoutError()
        return self.prs.get(sha, [])
    def closed_pull_candidates(self, branch, sha): return self.closed.get((branch,sha), []), self.closed_complete
    def manifest(self, tag): return copy.deepcopy(self.manifests[tag])
    def release(self, channel, version, sha, history=None, **kw):
        tag=notes.tag_for(channel,version)
        self.rows.append(dict(tag_name=tag,draft=False,prerelease=channel=='develop')|kw)
        self.tags[tag]=sha
        self.manifests[tag]=dict(schemaVersion=1,version=version,channel=channel,platforms={'fixture':{'full':{'sha256':'f'*64,'size':100}}})
        if history is not None: self.manifests[tag][notes.KEY]=history
        return tag
    def pr(self, sha, number, branch, body, head='feature'):
        self.prs[sha]=[dict(number=number,state='closed',merged_at='2026-12-30T00:00:00Z',merge_commit_sha=sha,
                         base=dict(ref=branch,repo=dict(full_name=self.repo)),head=dict(ref=head,repo=dict(full_name=self.repo)),
                         title='RAW COMMIT TITLE must not be rendered',body=body)]


class ReleaseNotesTest(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory(); self.addCleanup(self.tmp.cleanup)
        self.old=os.getcwd(); os.chdir(self.tmp.name); self.addCleanup(os.chdir,self.old)
        self.git('init','-q','--initial-branch=develop'); self.git('config','user.name','Fixture'); self.git('config','user.email','fixture@example.invalid')
        self.n=0; self.api=API(); self.base=self.commit(); self.git('branch','master')
    def git(self,*args): return subprocess.check_output(['git',*args],text=True,stderr=subprocess.STDOUT).strip()
    def commit(self):
        self.n+=1; Path(f'file-{self.n}').write_text('synthetic'); self.git('add','.'); self.git('commit','-qm','RAW COMMIT must not be published'); return self.git('rev-parse','HEAD')
    def merge(self, number, branch='develop', summary='## 更新日志\n- 修复测试期间的界面显示'):
        self.git('checkout','-q',branch); self.git('checkout','-qb',f'feature-{number}'); self.commit(); self.git('checkout','-q',branch)
        self.git('merge','-q','--no-ff',f'feature-{number}','-m','raw merge'); sha=self.git('rev-parse','HEAD'); self.api.pr(sha,number,branch,summary); return sha
    def gen(self,channel,version,sha): return notes.generate_history(self.api,notes.Git(),channel,version,sha)
    def test_summary_only_explicit_chinese(self):
        self.assertEqual(notes.summary('## 测试\n不公开的其他正文\n## 更新日志\n- 改善多线任务\n1. 修复界面\n## 验收\n秘密'),['改善多线任务','修复界面'])
        for body in [None,'中文正文','## 更新日志\nraw commit','## 更新日志\n访问 https://example.invalid','## 更新日志\n- 中文\n## 更新日志\n- 中文','## 更新日志\n<中文>','## 更新日志\n- @某人','```md\n## 更新日志\n- 不该公开示例\n```','## 更新日志\n'+'中'*141]:
            self.assertIsNone(notes.summary(body),str(body))
    def test_hidden_markdown_never_reaches_release(self):
        hidden = [
            "<!--\n## 更新日志\n- 仅供内部模板示例，不应公开\n## 其它说明\n-->",
            "    ## 更新日志\n    - 缩进代码内的秘密",
            "<details open>\n<summary>内部示例</summary>\n## 更新日志\n- 内部排查例子\n</details>",
            "<div>\n<details>\n## 更新日志\n- 嵌套秘密\n</details>\n</div>",
            "> ## 更新日志\n> - 引用的内部说明",
            "> <!--\n## 更新日志\n- 引用注释内的秘密\n-->",
            "> <details>\n## 更新日志\n- 引用HTML内的秘密\n</details>",
            "> ```md\n> <details>\n> ## 更新日志\n> - 引用代码内的秘密\n> ```",
            "- <!-- 模板示例 -->\n  ## 更新日志\n  - 列表里的秘密",
            "```md\n## 更新日志\n- fenced秘密\n```not-closing\n## 更新日志\n- 仍在fence内\n```",
            "<details\n open>\n## 更新日志\n- 多行标签秘密\n</details>",
        ]
        for example in hidden:
            self.assertIsNone(notes.summary(example),example)
            self.assertEqual(notes.summary(example+"\n\n## 更新日志\n- 修复可见界面\n## 验证"),["修复可见界面"],example)
            self.assertEqual(notes.summary("## 更新日志\n- 修复可见界面\n\n"+example+"\n\n- 改善用户体验\n## 验证"),["修复可见界面","改善用户体验"],example)
        self.assertIsNone(notes.summary("- 模板示例\n  ## 更新日志\n  - 列表里的秘密"))
        self.assertIsNone(notes.summary("<!-- 未闭合\n## 更新日志\n- 不能发布"))
        self.assertIsNone(notes.summary("<details>\n## 更新日志\n- 不能发布"))
        self.assertIsNone(notes.summary("<details>\n> ```md\n> </details>\n> ```\n## 更新日志\n- 尚在details内\n</details>"))
        self.assertEqual(notes.summary("参考 <https://example.invalid> 和 `<details>` 示例\n\n## 更新日志\n- 正常修复"),["正常修复"])
        self.assertIsNone(notes.summary("## 更新日志\n- 外链 <https://example.invalid>"))

    def test_closed_inventory_exact_fallback_and_incomplete_gap(self):
        self.api.release('develop','1.0.0',self.base); a=self.merge(31)
        row=self.api.prs[a].pop(); self.api.closed[('develop',a)]=[row]
        e=self.gen('develop','1.0.1',a)['entries'][-1]; self.assertEqual([x['pr'] for x in e['summaries']],[31]); self.assertTrue(e['rangeComplete'])
        self.api.pull_errors.add(a)
        self.assertEqual([x['pr'] for x in self.gen('develop','1.0.1',a)['entries'][-1]['summaries']],[31])
        self.api.closed_complete=False; self.api.closed[('develop',a)]=[]
        e=self.gen('develop','1.0.1',a)['entries'][-1]; self.assertFalse(e['rangeComplete']); self.assertEqual(e['unknownCommits'],1); self.assertEqual(e['summaries'],[])
        bad=copy.deepcopy(row); bad['base']['repo']['full_name']='other/repo'; self.api.closed[('develop',a)]=[bad]
        self.assertEqual(self.gen('develop','1.0.1',a)['entries'][-1]['summaries'],[])
        bad=copy.deepcopy(row); bad['state']='open'; self.api.closed[('develop',a)]=[bad]
        self.assertEqual(self.gen('develop','1.0.1',a)['entries'][-1]['summaries'],[])
        bad=copy.deepcopy(row); bad['merged_at']=None; self.api.closed[('develop',a)]=[bad]
        self.assertEqual(self.gen('develop','1.0.1',a)['entries'][-1]['summaries'],[])
        self.api.closed[('develop',a)]=[row,copy.deepcopy(row)]
        self.assertFalse(self.gen('develop','1.0.1',a)['entries'][-1]['rangeComplete'])

    def test_closed_cache_is_bounded_and_retains_exact_prior_page(self):
        api=notes.Github('fixture/nova'); calls=[]; sha='a'*40
        def response(endpoint):
            calls.append(endpoint)
            page=int(endpoint.rsplit('=',1)[-1])
            if page==1: return [{'merge_commit_sha':sha,'number':1}]+[{}]*99
            if page==2: return [{}]*100
            raise TimeoutError()
        api.api=response
        self.assertEqual(api.closed_pull_candidates('develop',sha),([{'merge_commit_sha':sha,'number':1}],False))
        self.assertEqual(api.closed_pull_candidates('develop','b'*40),([],False));self.assertEqual(len(calls),3)

    def test_stable_promotion_with_unique_hotfix_keeps_outer_summary(self):
        self.git('checkout','-q','master'); hotfix=self.commit(); self.api.release('release','2.0.0',hotfix)
        self.merge(41); self.git('checkout','-q','master'); self.git('merge','-q','--no-ff','--no-commit','develop')
        self.git('read-tree','--reset','-u','develop');self.git('commit','-qm','exact develop promotion removes hotfix'); sha=self.git('rev-parse','HEAD')
        self.api.pr(sha,42,'master','## 更新日志\n- 稳定版同步移除了旧独有热修复',head='develop')
        e=self.gen('release','2.0.1',sha)['entries'][-1];self.assertFalse(e['rangeComplete']);self.assertEqual([x['pr'] for x in e['summaries']],[42]);self.assertEqual(e['summaries'][0]['lines'],['稳定版同步移除了旧独有热修复'])

    def test_develop_real_range_history_direct_missing_and_retry(self):
        self.api.release('develop','1.0.0',self.base)
        a=self.merge(1); direct=self.commit(); b=self.merge(2,summary='no public summary')
        self.api.release('develop','1.0.8',b) # future out-of-order release must not be previous
        self.api.release('develop','1.0.1',direct,draft=True)
        h=self.gen('develop','1.0.2',b); e=h['entries'][-1]
        self.assertEqual((e['fromVersion'],e['rangeComplete'],e['missingPrs'],e['unknownCommits']),('1.0.0',True,1,1)); self.assertEqual([x['pr'] for x in e['summaries']],[1])
        self.assertNotIn('RAW COMMIT',notes.render_body(h)); self.api.release('develop','1.0.2',b,h)
        h2=self.gen('develop','1.0.3',b); self.assertEqual(len(h2['entries']),2); self.assertEqual(h2['entries'][-1]['summaries'],[]); self.assertIn('无新增变更',notes.render_body(h2))
        c=self.merge(3); self.api.release('develop','1.0.3',b,h2)
        self.assertEqual([x['pr'] for en in self.gen('develop','1.0.4',c)['entries'] for x in en['summaries']],[1,3])
    def test_stable_same_tree_promote_uses_real_develop_merges(self):
        self.api.release('release','2.0.0',self.base); self.merge(10); self.merge(11,summary='## 更新日志\n- 改善模型选择')
        self.git('checkout','-q','master'); self.git('merge','-q','--no-ff','develop','-m','RAW PROMOTION'); sha=self.git('rev-parse','HEAD'); self.api.pr(sha,12,'master','## 更新日志\n- 发布汇总',head='develop')
        e=self.gen('release','2.0.1',sha)['entries'][-1]; self.assertTrue(e['rangeComplete']); self.assertEqual([x['pr'] for x in e['summaries']],[10,11]); self.assertEqual(e['unknownCommits'],0)
        self.api.release('release','2.0.1',sha); stable=self.merge(13,'master','## 更新日志\n- 优化稳定版更新'); e=self.gen('release','2.0.2',stable)['entries'][-1]; self.assertEqual([x['pr'] for x in e['summaries']],[13]); self.assertTrue(e['rangeComplete'])
    def test_squash_promotion_and_no_baseline_disclose_gap(self):
        self.merge(20); self.api.release('release','3.0.0',self.base); self.git('checkout','-q','master'); self.git('merge','--squash','develop'); self.git('commit','-qm','raw squash'); sha=self.git('rev-parse','HEAD'); self.api.pr(sha,21,'master','## 更新日志\n- 优化更新功能',head='develop')
        e=self.gen('release','3.0.1',sha)['entries'][-1]; self.assertFalse(e['rangeComplete']); self.assertEqual([x['pr'] for x in e['summaries']],[21]); self.assertIn('无法核实',notes.render_body(self.gen('release','3.0.1',sha)))
        self.api.rows=[]; e=self.gen('release','3.0.1',sha)['entries'][-1]; self.assertIsNone(e['fromVersion']); self.assertFalse(e['rangeComplete'])
    def test_unrelated_or_ambiguous_metadata_not_summary(self):
        self.api.release('develop','1.0.0',self.base); a=self.merge(1); self.api.prs[a][0]['base']['repo']['full_name']='other/repo'; b=self.merge(2); self.api.prs[b].append(copy.deepcopy(self.api.prs[b][0])); e=self.gen('develop','1.0.2',b)['entries'][-1]; self.assertEqual(e['summaries'],[]); self.assertEqual(e['unknownCommits'],2); self.assertFalse(e['rangeComplete'])
    def test_canonical_platform_and_manifest_compat(self):
        self.api.release('develop','1.0.0',self.base); a=self.merge(1); h=self.gen('develop','1.0.1',a); tag=self.api.release('develop','1.0.1',a,h)
        manifest=copy.deepcopy(self.api.manifests[tag]); manifest.pop(notes.KEY); path=Path('manifest.json'); path.write_bytes(notes.pack(manifest))
        self.assertEqual(notes.copy_for_platform(self.api,'develop','1.0.1',a,'macos',path),h)
        self.assertTrue(notes.attach_notes(path,'develop','1.0.1',h)); actual=notes.read_file(path); self.assertEqual(actual.pop(notes.KEY),h); self.assertEqual(actual,manifest)
        self.assertIsNone(notes.canonical_history(self.api,'develop','1.0.1','f'*40)); self.assertIsNone(notes.manifest_notes(self.api.manifests[tag],'release','1.0.1'))
        self.api.manifests['macos-'+tag]=manifest; self.assertIsNone(notes.copy_for_platform(self.api,'develop','1.0.1',a,'macos',path))
        self.api.manifests['macos-'+tag]=notes.read_file(path); del self.api.manifests[tag]
        self.assertEqual(notes.copy_for_platform(self.api,'develop','1.0.1',a,'macos',path),h)
        self.assertIsNone(notes.copy_for_platform(self.api,'develop','1.0.1','f'*40,'macos',path))
        bad=copy.deepcopy(h); bad['entries'][0]['summaries'][0]['lines']=['<恶意>']; before=path.read_bytes(); self.assertFalse(notes.attach_notes(path,'develop','1.0.1',bad)); self.assertEqual(path.read_bytes(),before)
    def test_history_pruning_keeps_boundary_and_rejects_false_chain(self):
        first=notes.fallback_entry('1.0.0',self.base); h=notes.history_with('develop',first)
        for n in range(1,70):
            e=notes.fallback_entry(f'1.0.{n}',self.base,(f'1.0.{n-1}',self.base)); e['rangeComplete']=True; h=notes.history_with('develop',e,h)
        self.assertEqual(len(h['entries']),notes.MAX_ENTRIES); self.assertEqual(h['entries'][0]['fromVersion'],'1.0.5')
        bad=copy.deepcopy(h); bad['entries'][1]['fromSha']='f'*40; self.assertIsNone(notes.validate_history(bad,'develop','1.0.69'))
        bad=copy.deepcopy(h); bad['entries'][0]['fromVersion']=None; bad['entries'][0]['fromSha']=None; self.assertIsNone(notes.validate_history(bad,'develop','1.0.69'))

if __name__=='__main__': unittest.main()
