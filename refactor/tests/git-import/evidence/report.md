# A0 · Git 工作状态恢复运行记录

- 运行 ID：`run-20261202-151905`
- 结果：**PASS**
- 开始：2026-12-02T15:19:05  ·  结束：2026-12-02T15:19:11  ·  耗时 5.8s
- 运行时副本 HEAD：`79929b31d530454ec627f7a5c32dd515691ae7a3`（分支 candidate/a0）
- handoff.py SHA-256：`9f5c411293f60227f356bad4a70ec81b6adec45e8b27a9d59c0f780da5b46a43`
- 运行脚本 SHA-256：`85fe4c5f72e33cd176a067b6cdf421620657048af943e13a1df4576b73b1416e`
- Python：3.14.0  ·  Git：git version 2.45.1.windows.1  ·  平台：Windows-11-10.0.26200-SP0

## 夹具与交接摘要

- 本次测试根目录：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905`
- 源仓库 A：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\source-A`
- 种子仓库 B：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\seed-B`
- 较旧备份：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\older-backup`
- 共同提交：`8cfd4cd63cbbc851b8771f762bce4ca33172a922`
- 源端 HEAD：`e3464f18326135f26b8c269bf18c3187d9f27946`
- 登记分支：`feature`
- 线程夹具：`dc8b280f-0e18-4acf-ae41-7c7eb566fe46`
- 轮次：`12f4ef62-c3d8-4a08-b291-4b3803118132`
- 选入路径：`notes/a0-note.md`
- 封存包：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\sealed.zip`
- 恢复目录：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\restored`
- 封存回执：HEAD `e3464f18326135f26b8c269bf18c3187d9f27946`，包 SHA-256 `e69cd4ad58546ac3669899c13bf5a34c2ccd7b057b0c60453cfb3ea2ecbdc4d9`

## 层级核对

| 核对项 | 预期 | 实测 | 结果 |
|---|---|---|---|
| capture 退出码为 0 | `0` | `0` | PASS |
| 封存包 SHA-256（独立计算） | `"e69cd4ad58546ac3669899c13bf5a34c2ccd7b057b0c60453cfb3ea2ecbdc4d9"` | `"e69cd4ad58546ac3669899c13bf5a34c2ccd7b057b0c60453cfb3ea2ecbdc4d9"` | PASS |
| 封存包位于项目之外且存在 | `"项目外新文件"` | `"C:\\Users\\gjh\\vscodePronject\\codexDesk\\.local\\lanxi-refactor-20261202\\A0\\refactor\\tests\\git-import\\build\\run-20261202-151905\\sealed.zip"` | PASS |
| 封存回执 HEAD 与源端一致 | `"e3464f18326135f26b8c269bf18c3187d9f27946"` | `"e3464f18326135f26b8c269bf18c3187d9f27946"` | PASS |
| 封存回执线程与轮次一致 | `["dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | `["dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | PASS |
| 封存后源端工作树未变 | `"逐文件 SHA-256 不变"` | `"不变"` | PASS |
| 封存后源端状态与索引未变 | `"HEAD/索引树/状态/索引散列一致"` | `"一致"` | PASS |
| 清单基线为共同提交 | `"8cfd4cd63cbbc851b8771f762bce4ca33172a922"` | `"8cfd4cd63cbbc851b8771f762bce4ca33172a922"` | PASS |
| 清单分支与 HEAD | `["feature", "e3464f18326135f26b8c269bf18c3187d9f27946"]` | `["feature", "e3464f18326135f26b8c269bf18c3187d9f27946"]` | PASS |
| 清单索引散列与源端一致 | `"482dad10858e08153f876224f857f0b77b02d1429753537696f7f992025018ab"` | `"482dad10858e08153f876224f857f0b77b02d1429753537696f7f992025018ab"` | PASS |
| 清单线程与轮次 | `["dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | `["dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | PASS |
| 清单文件恰为两层修改、删除与选入文件 | `["note.txt", "remove.txt", "notes/a0-note.md"]` | `["note.txt", "notes/a0-note.md", "remove.txt"]` | PASS |
| 清单对象散列全部匹配 | `"全部匹配"` | `"全部匹配"` | PASS |
| 清单对象集合与包内文件一致 | `"清单即成员表"` | `["commits.bundle", "files/0", "files/2", "index.patch", "manifest.json", "session.jsonl"]` | PASS |
| 未推送提交已入包 | `"包含 commits.bundle"` | `["commits.bundle", "files/0", "files/2", "index.patch", "session.jsonl"]` | PASS |
| 清单 note.txt 工作树对象为未暂存版本 | `"d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4"` | `"d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4"` | PASS |
| 清单删除文件无工作树对象 | `null` | `null` | PASS |
| 清单选入文件标记为新增且对象匹配 | `true` | `true` | PASS |
| 恢复目标此前不存在 | `false` | `false` | PASS |
| restore 退出码为 0 | `0` | `0` | PASS |
| 恢复回执指向新目录、HEAD 与原线程 | `["C:\\Users\\gjh\\vscodePronject\\codexDesk\\.local\\lanxi-refactor-20261202\\A0\\refactor\\tests\\git-import\\build\\run-20261202-151905\\restored", "e3464f18326135f26b8c269bf18c3187d9f27946", "dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | `["C:\\Users\\gjh\\vscodePronject\\codexDesk\\.local\\lanxi-refactor-20261202\\A0\\refactor\\tests\\git-import\\build\\run-20261202-151905\\restored", "e3464f18326135f26b8c269bf18c3187d9f27946", "dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "12f4ef62-c3d8-4a08-b291-4b3803118132"]` | PASS |
| 恢复目录回执字段完整 | `"head/package/thread/turn/included/cwd 匹配"` | `{"version": 1, "project": "a0-git-import", "head": "e3464f18326135f26b8c269bf18c3187d9f27946", "package_sha256": "e69cd4ad58546ac3669899c13bf5a34c2ccd7b057b0c60453cfb3ea2ecbdc4d9", "cwd": ".", "thread": "dc8b280f-0e18-4acf-ae41-7c7eb566fe46", "turn": "12f4ef62-c3d8-4a08-b291-4b3803118132", "rollout": "rollout-2026-12-02T08-10-00-dc8b280f-0e18-4acf-ae41-7c7eb566fe46.jsonl", "sha256": "3964cf67792e068a7b8a0cbd5aa682c63472d0294bb8a596b108a08b6a4ee779", "included": ["notes/a0-note.md"]}` | PASS |
| 恢复目录内会话与清单散列一致 | `"3964cf67792e068a7b8a0cbd5aa682c63472d0294bb8a596b108a08b6a4ee779"` | `"3964cf67792e068a7b8a0cbd5aa682c63472d0294bb8a596b108a08b6a4ee779"` | PASS |
| 分支一致 | `"feature"` | `"feature"` | PASS |
| HEAD 一致 | `"e3464f18326135f26b8c269bf18c3187d9f27946"` | `"e3464f18326135f26b8c269bf18c3187d9f27946"` | PASS |
| HEAD 树一致 | `"043d18cd645fb296adc3b24f7c99e0319b1e7166"` | `"043d18cd645fb296adc3b24f7c99e0319b1e7166"` | PASS |
| 未推送提交序列一致 | `["e3464f18326135f26b8c269bf18c3187d9f27946"]` | `["e3464f18326135f26b8c269bf18c3187d9f27946"]` | PASS |
| 索引树一致（git write-tree） | `"b161327a101346352618068eb77488fad7fee97b"` | `"b161327a101346352618068eb77488fad7fee97b"` | PASS |
| 索引散列一致 | `"482dad10858e08153f876224f857f0b77b02d1429753537696f7f992025018ab"` | `"482dad10858e08153f876224f857f0b77b02d1429753537696f7f992025018ab"` | PASS |
| 暂存层 note.txt 为 index-version | `"index-version\n"` | `"index-version\n"` | PASS |
| 工作树 note.txt 为 worktree-version | `["d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4", "worktree-version\n"]` | `["d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4", "worktree-version\n"]` | PASS |
| note.txt 两层状态均为 MM | `"MM"` | `"MM"` | PASS |
| git status --porcelain=v1 条目一致 | `[{"code": "MM", "path": "note.txt"}, {"code": "??", "path": "notes/"}, {"code": " D", "path": "remove.txt"}]` | `[{"code": "MM", "path": "note.txt"}, {"code": "??", "path": "notes/"}, {"code": " D", "path": "remove.txt"}]` | PASS |
| 受控文件删除状态保留 | `"文件不存在且状态为 \" D\""` | `[false, " D"]` | PASS |
| 选入未跟踪文件存在、哈希一致且仍为未跟踪 | `["24bb7165dda090cc4eccbef149371e0b08d281e422878a396d1f97b08dee0a12", true, true]` | `["24bb7165dda090cc4eccbef149371e0b08d281e422878a396d1f97b08dee0a12", true, true]` | PASS |
| 未选入的未跟踪文件未被带入 | `false` | `false` | PASS |
| 忽略文件未被带入 | `false` | `false` | PASS |
| 恢复仓库未带远程 | `[]` | `[]` | PASS |
| 恢复后暂存层差异为 index-version | `"+index-version"` | `"diff --git a/note.txt b/note.txt\nindex 1f04f93..c8aa980 100644\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-baseline-version\n+index-version"` | PASS |
| 恢复后未暂存层差异为 worktree-version | `"+worktree-version"` | `"diff --git a/note.txt b/note.txt\nindex c8aa980..01e9d5d 100644\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-index-version\n+worktree-version"` | PASS |
| 种子仓库 B 未被修改 | `{"head": "8cfd4cd63cbbc851b8771f762bce4ca33172a922", "status": [], "commits": "1", "remotes": []}` | `{"head": "8cfd4cd63cbbc851b8771f762bce4ca33172a922", "status": [], "commits": "1", "remotes": []}` | PASS |
| 恢复后源端目录仍逐字节保留 | `"逐文件 SHA-256 不变"` | `"不变"` | PASS |
| 差异清单逐路径匹配 | `"全部路径期望=实测"` | `"全部匹配"` | PASS |
| 未解决合并时 capture 被拒绝 | `1` | `1` | PASS |
| 拒绝原因指向未结束的 Git 操作 | `"包含“请先结束正在进行的 Git 操作”"` | `"交接失败：请先结束正在进行的 Git 操作"` | PASS |
| 未解决合并未生成封存包 | `"不存在"` | `false` | PASS |
| 拒绝后源目录逐字节保留 | `"逐文件 SHA-256 不变"` | `"不变"` | PASS |
| 拒绝后冲突状态保留 | `"冲突条目、MERGE_HEAD 与状态一致"` | `[{"code": "UU", "path": "conflict.txt"}]` | PASS |
| 冲突标记仍在工作树 | `"包含冲突标记"` | `"<<<<<<< HEAD\nright-version\n=======\nleft-version\n>>>>>>> left"` | PASS |

## 差异清单（较旧备份 → 源端 → 恢复目录）

逐路径核对。较旧备份为共同基线的 `git archive` 快照；采用来源均为源端 A 的当前状态。

| 路径 | 较旧备份 | 源端 HEAD | 源端索引 | 源端工作树 | 采用来源 | 期望恢复 | 实测恢复 | 结果 |
|---|---|---|---|---|---|---|---|---|
| .gitignore | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | 源端 A 工作树 | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | 6331761e28d3499cb6e36a904df0a7b1bf7cf69c5fa6a28fd20a93e410f9cdde | PASS |
| ignored.log | absent | absent | absent | 185e588594cc3b4979d5a7f124703ab0a50a304c8ec5f9a426f4c42b2a0a28a4 | 不纳入交接（忽略文件） | absent | absent | PASS |
| kept.txt | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | 源端 A 工作树 | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | 6e2e22101660aaf0c4aaa8f4528633810bcd8b3ece00ad855ffa6cbb56a0b147 | PASS |
| local.txt | absent | e96aa0ccb2681ac45e15894e99d67e0798ac5670087af2ce3c7c4cbc1cfe940b | e96aa0ccb2681ac45e15894e99d67e0798ac5670087af2ce3c7c4cbc1cfe940b | e96aa0ccb2681ac45e15894e99d67e0798ac5670087af2ce3c7c4cbc1cfe940b | 源端 A 工作树 | e96aa0ccb2681ac45e15894e99d67e0798ac5670087af2ce3c7c4cbc1cfe940b | e96aa0ccb2681ac45e15894e99d67e0798ac5670087af2ce3c7c4cbc1cfe940b | PASS |
| note.txt | 88a0693e12213d3f6fae794bfacdd4c8152df9af4ec2d1cb896f6586599450ec | 88a0693e12213d3f6fae794bfacdd4c8152df9af4ec2d1cb896f6586599450ec | 07a992c10c397142e44a163cfc6e8727becfb323240d22a66820313357931cbe | d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4 | 源端 A 工作树 | d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4 | d8409248b44f42d432c71caa6c051ad01fb56377f11755d960efac55a55d8af4 | PASS |
| notes/a0-note.md | absent | absent | absent | 24bb7165dda090cc4eccbef149371e0b08d281e422878a396d1f97b08dee0a12 | 源端 A 工作树（明确 --include 选入） | 24bb7165dda090cc4eccbef149371e0b08d281e422878a396d1f97b08dee0a12 | 24bb7165dda090cc4eccbef149371e0b08d281e422878a396d1f97b08dee0a12 | PASS |
| notes/private.txt | absent | absent | absent | c6f5a742ad2887c3a65d5afb62d01dd72349479c576b58ffde9dc167ea5cc51b | 不纳入交接（未选入） | absent | absent | PASS |
| remove.txt | ae06c7f28c1d8febec1bee40437749fc36a04f56eefb111e41f53bbf36b2128a | ae06c7f28c1d8febec1bee40437749fc36a04f56eefb111e41f53bbf36b2128a | ae06c7f28c1d8febec1bee40437749fc36a04f56eefb111e41f53bbf36b2128a | absent | 源端 A 删除意图 | absent | absent | PASS |

## 未解决合并阻断

- 独立夹具：`C:\Users\gjh\vscodePronject\codexDesk\.local\lanxi-refactor-20261202\A0\refactor\tests\git-import\build\run-20261202-151905\merge-source`，共同提交 `528d9c25a21c77812569fd36f4ef225ac29100f4`
- capture 退出码：1；封存包存在：False
- 拒绝原因：交接失败：请先结束正在进行的 Git 操作
- 源目录逐文件 SHA-256、冲突条目、MERGE_HEAD 与冲突标记均保持不变。

## 未验证项

- 真实 Codex CLI 续接与目标机执行：本单只验证 Git 层，使用现有测试同款隔离线程夹具；真实原线程接续由 C0 验证。
- 第二台物理设备、真实备份服务与网络传输：两端为同一台机器上的独立目录。
- LFS、子模块、稀疏检出、特殊索引标志和在途 rebase/merge 之外的 Git 操作：R51 明确留待后续，见 docs/HANDOFF.md。
- 恢复目录已存在、断电容灾、并发写入与超大对象：不在本单范围。

## 复跑

```powershell
py -3 refactor/tests/git-import/run_git_import.py
```

每次运行使用新的时间戳运行目录，完整夹具保留在 `refactor/tests/git-import/build/`；证据目录中的同名前次记录会被本次覆盖，可用 `--evidence` 另行保存。命令原始记录同时写入运行目录的 `commands.log`，证据副本为 `commands.txt`。
