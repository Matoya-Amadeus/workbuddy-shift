    // ------------------------------------------------------------------
    // 关进程前的自我保护（`windows/self_guard.rs`）
    //
    // 判定是纯函数，所以「链尾 / 自指环 / A↔B 环 / 深度上限」这些真快照里造不出来的
    // 边界全都能在三个平台上单测；只有最后一条真实快照用例带 Windows cfg（只读进程表，
    // 不碰任何进程）。
    // ------------------------------------------------------------------

    /// 目标都不在祖先链上 → 可以关。
    #[test]
    fn clear_when_no_target_is_our_ancestor() {
        let ancestors = [4242, 1000, 4];
        assert_eq!(
            self_tree_risk(&[5001, 5002], Some(&ancestors)),
            SelfTreeRisk::Clear
        );
    }

    /// 目标就是我们的祖先 → 必须拒绝，且点名**第一个**命中的目标（顺序稳定可复现）。
    ///
    /// **守住 fail-closed 的用例之一**：`[9001, 4242, 4]` 里 4242 是祖先，判定必须落
    /// `InTargetTree`，`close_workbuddy_windows` 据此在动手前返回错误 —— 挡的就是
    /// 「WorkBuddy 与 WorkBuddy Shift 一起消失」。
    #[test]
    fn in_target_tree_names_the_first_hit() {
        let ancestors = [4242, 1000, 4];
        assert_eq!(
            self_tree_risk(&[9001, 4242, 4], Some(&ancestors)),
            SelfTreeRisk::InTargetTree { target_pid: 4242 }
        );
        assert_eq!(
            self_tree_risk(&[4, 4242], Some(&ancestors)),
            SelfTreeRisk::InTargetTree { target_pid: 4 }
        );
    }

    /// **守住 fail-closed 的主用例**：拿不到祖先链 / 拿到空集都不能当成「安全」。
    ///
    /// 第一条正是 `own_ancestor_rows()` 返回 `None`（快照句柄无效 / `Process32FirstW`
    /// 失败 / 遍历出错）时的分支：必须落 `Unknown` 而不是 `Clear`，`inspect_self` 据此
    /// 拒绝切号，而不是像旧实现那样静默按 `/T` 去杀。
    #[test]
    fn unknown_ancestors_never_mean_safe() {
        // 快照不可用（句柄无效 / 首条读不到 / 遍历出错）。
        assert!(matches!(
            self_tree_risk(&[9001], None),
            SelfTreeRisk::Unknown { .. }
        ));
        // 快照可用但一条父进程都没有：只可能是父记录被回收/权限异常。
        let empty: [u32; 0] = [];
        assert!(matches!(
            self_tree_risk(&[9001], Some(&empty)),
            SelfTreeRisk::Unknown { .. }
        ));
        // 两种 Unknown 都要带可读原因（用于 error.log 区分「证明不了」）。
        let risk = self_tree_risk(&[9001], None);
        assert!(matches!(risk, SelfTreeRisk::Unknown { .. }), "{risk:?}");
        if let SelfTreeRisk::Unknown { reason } = &risk {
            assert!(!reason.is_empty(), "{reason}");
        }
    }

    /// 没有要关的目标 → 直接 Clear（不存在破坏性动作，不必抓快照）。
    #[test]
    fn no_target_pids_is_clear_even_without_ancestors() {
        assert_eq!(self_tree_risk(&[], None), SelfTreeRisk::Clear);
        assert_eq!(self_tree_risk(&[], Some(&[])), SelfTreeRisk::Clear);
        assert_eq!(self_tree_risk(&[], Some(&[4242])), SelfTreeRisk::Clear);
    }

    /// `/T` 闸门：只有「证明安全 且 不在 Job 内」才允许连子树。
    #[test]
    fn tree_kill_requires_proven_safe_and_outside_job() {
        let clear = SelfTreeRisk::Clear;
        assert!(allow_tree_kill(&clear, false));
        assert!(!allow_tree_kill(&clear, true), "在 Job 内不许 /T");
        assert!(!allow_tree_kill(
            &SelfTreeRisk::InTargetTree { target_pid: 7 },
            false
        ));
        assert!(!allow_tree_kill(
            &SelfTreeRisk::Unknown {
                reason: "x".to_string()
            },
            false
        ));
    }

    /// `IsProcessInJob` 调用失败必须保守当成「在 Job 内」。
    #[test]
    fn job_probe_failure_is_treated_as_inside_job() {
        assert!(in_job_from_probe(false, false), "调用失败不等于安全");
        assert!(in_job_from_probe(false, true));
        assert!(in_job_from_probe(true, true));
        assert!(!in_job_from_probe(true, false), "明确不在 Job 内才放行 /T");
    }

    /// 正常链 + 链尾：向上走完为止；链尾（父 PID 为 0 / 起点已退出）返回已收集的链。
    ///
    /// 这是「链尾返还已收集的链」这条语义的回归用例：旧版本若把链尾也当失败返回 `None`，
    /// fail-closed 会让**所有**正常机器都切不了号。
    #[test]
    fn ancestor_chain_walks_up_and_stops_at_chain_end() {
        // 5001 → 4000 → 400 → 4，4 的父 PID 为 0（链尾）；9001 是无关进程。
        let snapshot = [(5001, 4000), (4000, 400), (400, 4), (4, 0), (9001, 4)];
        assert_eq!(ancestor_chain(5001, &snapshot), vec![4000, 400, 4]);
        // 起点不在快照里（进程已退出）→ 空链，且这**不是**探测失败。
        assert_eq!(ancestor_chain(7777, &snapshot), Vec::<u32>::new());
        // 直接父进程就是链尾。
        assert_eq!(ancestor_chain(6001, &[(6001, 0)]), Vec::<u32>::new());
        // 空快照不 panic。
        assert_eq!(ancestor_chain(6001, &[]), Vec::<u32>::new());
    }

    /// 环：自指 `P → P`、回边 `A → B → A`、长环 `A → B → C → A` 都必须停下来，
    /// 且**不能把起点写进链**（否则会把自身误判成待关目标，白拒绝一次切号）。
    #[test]
    fn ancestor_chain_stops_on_self_loop_and_cycles() {
        assert_eq!(ancestor_chain(1234, &[(1234, 1234)]), Vec::<u32>::new());
        assert_eq!(
            ancestor_chain(1234, &[(1234, 5678), (5678, 1234)]),
            vec![5678]
        );
        let ring = [(10, 20), (20, 30), (30, 10)];
        assert_eq!(ancestor_chain(10, &ring), vec![20, 30]);
        assert_eq!(ancestor_chain(20, &ring), vec![30, 10]);
    }

    /// 深度上限：1000 层线性链必须被 `MAX_ANCESTOR_DEPTH` 截断，不能无限走。
    #[test]
    fn ancestor_chain_respects_depth_cap() {
        let deep: Vec<(u32, u32)> = (0..1000u32).map(|i| (10_000 + i, 10_001 + i)).collect();
        let chain = ancestor_chain(10_000, &deep);
        assert_eq!(chain.len(), MAX_ANCESTOR_DEPTH);
        assert_eq!(chain.first(), Some(&10_001));
        assert_eq!(chain.last(), Some(&(10_000 + MAX_ANCESTOR_DEPTH as u32)));
    }

    /// 真实快照自检：**只读**进程表，不碰任何进程（可安全跑在本机与 CI）。
    ///
    /// 同时守住两件事：FFI 布局正确（能读出自家父进程），耗时是毫秒级 —— 一旦有人把
    /// 实现换回 PowerShell（本机实测 1220–1478 ms），1s 预算会直接失败。
    #[cfg(target_os = "windows")]
    #[test]
    fn own_ancestor_rows_reads_real_snapshot_in_milliseconds() {
        let started = std::time::Instant::now();
        let rows = own_ancestor_rows();
        let elapsed = started.elapsed();
        let chain = rows.map(|rows| rows.into_iter().map(|(pid, _)| pid).collect::<Vec<u32>>());
        println!(
            "Toolhelp32 祖先链耗时 {elapsed:?}，链={:?}",
            chain.as_deref().unwrap_or(&[])
        );
        assert!(
            chain.is_some(),
            "进程内快照不应失败：不依赖外部进程与用户策略"
        );
        let chain = chain.unwrap_or_default();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "祖先链探测必须毫秒级，实测 {elapsed:?}"
        );
        assert!(!chain.is_empty(), "测试进程一定有父进程：{chain:?}");
        assert!(chain.len() <= MAX_ANCESTOR_DEPTH, "{chain:?}");
        assert!(chain.iter().all(|pid| *pid != 0), "{chain:?}");
    }

    /// 祖先链的日志表示：空集也要可读，非空时按 PID 顺序紧凑输出。
    #[test]
    fn chain_text_is_readable_for_both_empty_and_filled() {
        assert_eq!(chain_text(&[]), "（空）");
        assert_eq!(chain_text(&[4242, 1000, 4]), "4242,1000,4");
    }

    /// 两种拒绝文案必须说清「已取消 / 未关闭未写入 / 怎么修」，且互相可区分。
    #[test]
    fn refusal_messages_are_actionable_and_distinguishable() {
        let in_tree = in_target_tree_message("WorkBuddy", 4242);
        assert!(in_tree.contains("已取消切换"), "{in_tree}");
        assert!(in_tree.contains("4242"), "{in_tree}");
        assert!(in_tree.contains("未关闭 WorkBuddy"), "{in_tree}");
        assert!(in_tree.contains("未改动认证文件"), "{in_tree}");
        assert!(in_tree.contains("桌面快捷方式"), "{in_tree}");

        let reason = "进程快照不可用（Toolhelp32 快照创建或遍历失败）";
        let unknown = unknown_ancestors_message("WorkBuddy", reason);
        assert!(unknown.contains("已取消切换"), "{unknown}");
        assert!(unknown.contains("无法确认"), "{unknown}");
        assert!(unknown.contains(reason), "{unknown}");
        assert!(unknown.contains("未改动认证文件"), "{unknown}");
        assert_ne!(in_tree, unknown, "两种失败必须能区分");
    }

    // ------------------------------------------------------------------
    // 宿主家族（2026-12-06 现场）：从工作台/宿主的终端里拉起本工具后切号，
    // 客户端退出时 Job 关闭，本工具被系统连带结束。判定必须能点名宿主。
    // ------------------------------------------------------------------

    /// 宿主家族只认客户端本身，**不认本工具与它的伴生进程**。
    ///
    /// 负向样本是这条用例的重点：把 `workbuddy-shift*` 或 `companion-runtime` 算成宿主，
    /// 「自己启动自己」「悬浮窗拉起主程序」这类合法场景就会永远切不了号。
    #[test]
    fn host_family_excludes_self_and_companion() {
        for host in [
            "WorkBuddy.exe",
            "WorkBuddy-app.exe",
            r"C:\Program Files\WorkBuddy\WorkBuddyAI.exe",
            "CodeBuddy.exe",
            "CodeBuddy CN.exe",
            "codebuddy.exe",
            "WORKBUDDY-APP.EXE",
            "WorkBuddy Code.exe",
            "WorkBuddy Code CN.exe",
            r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code\WorkBuddy Code.exe",
            r"C:\Users\A\AppData\Local\Programs\WorkBuddy Code CN\WorkBuddy Code CN.exe",
        ] {
            assert!(is_host_process_name(host), "应判为宿主：{host}");
        }
        for other in [
            "workbuddy-shift.exe",
            "workbuddy-shift-desktop.exe",
            r"D:\WorkBuddy Shift\workbuddy-shift-desktop.exe",
            "companion-runtime.exe",
            "powershell.exe",
            "explorer.exe",
            "workbuddy-cu.exe",
            "crashpad_handler.exe",
            "",
        ] {
            assert!(!is_host_process_name(other), "不应判为宿主：{other}");
        }
    }

    /// 真实快照上的宿主判定（只读）：打印本进程的「pid:父映像名」，并证明分层正确。
    ///
    /// 断言的是一条**结构**事实：`self_tree_risk` 只回答「目标在不在链上」，宿主层由
    /// `inspect_self` 叠加。所以「目标不在链上」时纯函数必须仍给 `Clear` —— 宿主判定
    /// 不能被塞进纯函数里（那样每个调用方都得自己再判一次宿主）。
    #[cfg(target_os = "windows")]
    #[test]
    fn real_snapshot_host_probe_is_read_only_and_stays_layered() {
        let rows = own_ancestor_rows().expect("进程内快照应可用（否则已是 fail-closed）");
        println!("祖先链（pid:name）={rows:?}");
        let chain: Vec<u32> = rows.iter().map(|(pid, _)| *pid).collect();
        let hit = host_hit(&chain, &rows);
        println!("宿主命中={hit:?}；Job 成员={:?}", self_job_process_ids());

        assert!(!chain.is_empty(), "测试进程一定有父进程");
        let far = u32::MAX - 1;
        assert_eq!(
            self_tree_risk(&[far], Some(&chain)),
            SelfTreeRisk::Clear,
            "目标不在链上时纯函数必须仍给 Clear：宿主层不在这里"
        );
    }

    /// `inspect_self` 在**当前进程**上自洽（只读，不关任何进程）。
    ///
    /// 不断言「一定是 Clear」：从工作台 / 终端 / IDE 里跑测试时本来就可能命中宿主，
    /// 断言成环境相关只会让本机与 CI 互相打架。这里守住的是「结论的形状」：
    /// 命中宿主时必须给出真实 PID + 宿主家族映像名，否则文案会指错人。
    #[cfg(target_os = "windows")]
    #[test]
    fn real_snapshot_inspect_self_is_consistent() {
        let far = u32::MAX - 1;
        let guard = inspect_self(&[far]);
        println!("inspect_self 结论={:?}", guard.risk);

        match &guard.risk {
            SelfTreeRisk::InHostTree {
                host_pid,
                host_name,
            } => {
                assert_ne!(*host_pid, 0, "宿主 PID 不能是 0");
                assert!(
                    is_host_process_name(host_name),
                    "点名的宿主必须真的属于宿主家族：{host_name}"
                );
            }
            SelfTreeRisk::InTargetTree { target_pid } => {
                assert_eq!(*target_pid, far, "目标只有一个，命中的只能它")
            }
            SelfTreeRisk::Clear | SelfTreeRisk::Unknown { .. } => {}
        }
    }

    /// 宿主判定按传入顺序取**第一个**命中，且跳过快照里没有名字的 PID。
    #[test]
    fn host_hit_is_ordered_and_skips_unknown_names() {
        let names = vec![
            (11u32, "powershell.exe".to_string()),
            (22u32, "WorkBuddy-app.exe".to_string()),
            (33u32, "CodeBuddy.exe".to_string()),
        ];
        assert_eq!(
            host_hit(&[11, 22, 33], &names),
            Some((22, "WorkBuddy-app.exe".to_string()))
        );
        // 99 不在 names 里（快照没有它）：跳过，不能靠「没名字」判成宿主。
        assert_eq!(
            host_hit(&[99, 33], &names),
            Some((33, "CodeBuddy.exe".to_string()))
        );
        assert_eq!(host_hit(&[11, 99], &names), None);
        assert_eq!(host_hit(&[], &names), None);
    }

    /// `InHostTree` 必须像其它非 `Clear` 结论一样禁止 `/T`，文案点名宿主并给出修法。
    #[test]
    fn in_host_tree_refuses_and_explains() {
        let risk = SelfTreeRisk::InHostTree {
            host_pid: 4242,
            host_name: "WorkBuddy-app.exe".to_string(),
        };
        assert!(!allow_tree_kill(&risk, false));
        assert!(!allow_tree_kill(&risk, true));

        let message = in_host_tree_message("WorkBuddy", "WorkBuddy-app.exe", 4242);
        assert!(message.contains("已取消切换"), "{message}");
        assert!(message.contains("WorkBuddy-app.exe"), "{message}");
        assert!(message.contains("4242"), "{message}");
        assert!(message.contains("未关闭 WorkBuddy"), "{message}");
        assert!(message.contains("未改动认证文件"), "{message}");
        assert!(message.contains("桌面快捷方式"), "{message}");
        // 与「目标就是祖先」的文案必须能区分：那条说的是「父链命中」。
        assert!(!message.contains("父链命中"), "{message}");
    }

    // ==================================================================
    // QA 补充（严过关）：独立设计的**证伪**用例。
    //
    // 目的不是重复工程师的断言，而是尽量让「把保护写错」的实现红掉：
    // 当祖先探测失败/空集被当成 Clear、当 `/T` 闸门漏掉 `in_job`、当环/悬挂 PID
    // 让链推演失控时，下面这些用例必须有红。已用变异测试逐条验证（见测试报告）。
    // ==================================================================

    /// QA-1（对应 A①）：**用真实快照**构造「本进程就在某个待关目标的子树内」。
    ///
    /// 不像工程师那样只喂人造数组：这里取 `own_ancestor_rows()` 的**真实**结果当祖先链，
    /// 再把链上的真实祖先进 PID 当作「待关目标」，必须落 `InTargetTree` —— 也就是
    /// `close_workbuddy_windows` 里 `return Err` 的那条分支。只读，不碰任何进程。
    #[cfg(target_os = "windows")]
    #[test]
    fn qa_real_ancestor_used_as_target_is_in_target_tree() {
        let chain: Vec<u32> = own_ancestor_rows()
            .expect("进程内快照应可用（否则已是 fail-closed）")
            .into_iter()
            .map(|(pid, _)| pid)
            .collect();
        assert!(!chain.is_empty(), "测试进程一定有父进程：{chain:?}");
        for target in chain.iter().take(3) {
            let risk = self_tree_risk(&[*target], Some(&chain));
            assert_eq!(
                risk,
                SelfTreeRisk::InTargetTree { target_pid: *target },
                "真实祖先 {target} 被当成目标时必须判成在树内，链={chain:?}"
            );
            // 在目标树内时，无论是否在 Job 内都不许 `/T`。
            assert!(!allow_tree_kill(&risk, false));
            assert!(!allow_tree_kill(&risk, true));
        }
        // 对照组：用一个不可能在链上的 PID 当目标，同一条链必须给出 Clear
        // （防止「永远拒绝」的实现蒙混过关）。
        let far = u32::MAX - 1;
        assert_eq!(self_tree_risk(&[far], Some(&chain)), SelfTreeRisk::Clear);
    }

    /// QA-2（对应 B）：把 `None` 当 Clear 的实现必须红；空集同理。
    ///
    /// 与 `unknown_ancestors_never_mean_safe` 的差别：这里对**每种目标组合**都断言一遍，
    /// 并显式断言 `Unknown` 的两个 reason 文案不同 —— 「快照不可用」与「父记录缺失」
    /// 是两种不同的现场，日志里必须能分辨。
    #[test]
    fn qa_fail_open_none_or_empty_must_not_be_clear() {
        for pids in [vec![5001u32], vec![5001, 5002], vec![u32::MAX]] {
            assert!(
                matches!(self_tree_risk(&pids, None), SelfTreeRisk::Unknown { .. }),
                "探测失败绝不能当安全：{pids:?}"
            );
            assert!(
                matches!(
                    self_tree_risk(&pids, Some(&[])),
                    SelfTreeRisk::Unknown { .. }
                ),
                "空链绝不能当安全：{pids:?}"
            );
        }
        let failed = self_tree_risk(&[5001], None);
        let empty = self_tree_risk(&[5001], Some(&[]));
        match (&failed, &empty) {
            (
                SelfTreeRisk::Unknown { reason: a },
                SelfTreeRisk::Unknown { reason: b },
            ) => {
                assert_ne!(a, b, "两种 Unknown 的原因必须可区分：{a} / {b}");
                assert!(!a.is_empty() && !b.is_empty());
            }
            _ => panic!("两个分支都必须是 Unknown：{failed:?} / {empty:?}"),
        }
    }

    /// QA-3（对应 C）：`/T` 闸门的**完整真值表**（3 种 risk × 2 种 Job 状态 = 6 组），
    /// 外加 `SelfGuard` 包装层。任何「漏掉 `in_job`」或「把 InTargetTree/Unknown 当
    /// Clear」的变异都会在此红。
    #[test]
    fn qa_allow_tree_kill_truth_table_is_exhaustive() {
        let cases = [
            (SelfTreeRisk::Clear, false, true),
            (SelfTreeRisk::Clear, true, false),
            (SelfTreeRisk::InTargetTree { target_pid: 7 }, false, false),
            (SelfTreeRisk::InTargetTree { target_pid: 7 }, true, false),
            (
                SelfTreeRisk::Unknown {
                    reason: "x".to_string(),
                },
                false,
                false,
            ),
            (
                SelfTreeRisk::Unknown {
                    reason: "x".to_string(),
                },
                true,
                false,
            ),
        ];
        for (risk, in_job, expected) in cases {
            assert_eq!(
                allow_tree_kill(&risk, in_job),
                expected,
                "allow_tree_kill({risk:?}, in_job={in_job}) 必须是 {expected}"
            );
        }

        // `SelfGuard` 包装层与自由函数必须同源（防止包装层写歪）。
        let unknown_guard = SelfGuard {
            risk: SelfTreeRisk::Unknown {
                reason: "x".to_string(),
            },
            ancestors: None,
            in_job: false,
            // 纯函数判定用例不覆盖 KillOnClose 路径；该字段只在 inspect_self 采集时落值。
            job_kill_on_close: false,
        };
        assert!(!unknown_guard.allow_tree_kill());
        assert_eq!(unknown_guard.ancestors_or_empty(), &[] as &[u32]);

        let in_job_guard = SelfGuard {
            risk: SelfTreeRisk::Clear,
            ancestors: Some(vec![4242, 1000, 4]),
            in_job: true,
            job_kill_on_close: false,
        };
        assert!(!in_job_guard.allow_tree_kill(), "在 Job 内不许 /T");
        // 第二道闸门（tree_kill_hits_self）必须拿到祖先链而不是空集。
        assert_eq!(in_job_guard.ancestors_or_empty(), &[4242, 1000, 4]);
    }

    /// QA-4（对应 F）：**普通用户仍能切号**。快捷方式启动（父进程是 explorer）、
    /// 不在任何 Job 内：目标都不在祖先链 → Clear → 允许 `/T` → 关进程策略与修复前一致。
    #[test]
    fn qa_normal_user_outside_job_keeps_tree_kill_policy() {
        // explorer.exe 启动 Shift 后的形态：链里是 explorer 及其父，没有 WorkBuddy。
        let ancestors = [4242, 1000, 4];
        let pids = [5001, 5002, 5003];
        let risk = self_tree_risk(&pids, Some(&ancestors));
        assert_eq!(risk, SelfTreeRisk::Clear);
        let guard = SelfGuard {
            risk,
            ancestors: Some(ancestors.to_vec()),
            in_job: false,
            job_kill_on_close: false,
        };
        assert!(guard.allow_tree_kill(), "普通场景必须保留原 /T 策略");
        // 第二道闸门对每个目标都放行（不误伤正常用户）。
        for pid in pids {
            assert!(!tree_kill_hits_self(pid, guard.ancestors_or_empty()));
        }
    }

    /// QA-5（对应 F）：用户确实在某个**与客户端无关**的 Job 内（Windows Terminal / IDE 启动
    /// Shift）时，必须**降级而不是拒绝**：`/T` 关闭，但关进程本身照做，切号仍能完成。
    ///
    /// 这是最容易被「修坏」的一条：把 `in_job` 写成独立拒绝条件，所有从现代终端启动的
    /// 用户都会永久切不了号。
    #[test]
    fn qa_unrelated_job_degrades_instead_of_refusing() {
        let ancestors = [4242, 1000, 4];
        let risk = self_tree_risk(&[5001], Some(&ancestors));
        assert_eq!(
            risk,
            SelfTreeRisk::Clear,
            "不在目标的子树里就不能拒绝，哪怕在 Job 内"
        );
        assert!(!allow_tree_kill(&risk, true), "在 Job 内必须禁用 /T");
        // 拒绝只发生在 InTargetTree / Unknown 两个分支；Clear 分支一定会继续走关进程。
        assert!(
            !matches!(
                risk,
                SelfTreeRisk::InTargetTree { .. } | SelfTreeRisk::Unknown { .. }
            ),
            "Clear 不得进入拒绝分支"
        );
    }

    /// QA-6（对应 D）：**悬挂父 PID**（ppid 指向一个不在映射里的进程，例如父进程已退出、
    /// 或 PID 已被回收）必须终止推演并返回已收集的链，不能 panic、不能无限循环。
    ///
    /// 工程师的用例只覆盖了「起点不在快照里」，没有覆盖「链中间断掉」。
    #[test]
    fn qa_dangling_parent_pid_terminates_chain() {
        // 父进程已退出：5001 的父 999999 不在快照里。
        assert_eq!(ancestor_chain(5001, &[(5001, 999_999)]), vec![999_999]);
        // 链中间断掉：5001 → 4000，而 4000 的父 888888 不在映射里。
        assert_eq!(
            ancestor_chain(5001, &[(5001, 4000), (4000, 888_888)]),
            vec![4000, 888_888]
        );
        // 快照里同 PID 重复（异常数据）：取第一条，不 panic。
        assert_eq!(
            ancestor_chain(5001, &[(5001, 4000), (5001, 5000)]),
            vec![4000]
        );
    }

    /// QA-7（对应 D）：链里混入 `ppid = 0`（「没有父进程」哨兵）时，0 **绝不能进链**——
    /// 一旦进链，`self_tree_risk` 就可能把 PID 0 当成命中目标，或者让日志出现假祖先。
    #[test]
    fn qa_zero_ppid_never_enters_chain() {
        let snapshot = [(5001, 4000), (4000, 0)];
        let chain = ancestor_chain(5001, &snapshot);
        assert_eq!(chain, vec![4000]);
        assert!(!chain.contains(&0), "0 不是有效 PID：{chain:?}");
        // 起点自己的父就是 0 → 空链（不是 None，也不是 [0]）。
        assert!(ancestor_chain(4000, &snapshot).is_empty());
        // 防御：空链配非空目标必须落 Unknown，不能被当成安全。
        assert!(matches!(
            self_tree_risk(&[0], Some(&[])),
            SelfTreeRisk::Unknown { .. }
        ));
    }

    /// QA-8（对应 D）：**长环**（节点数 > `MAX_ANCESTOR_DEPTH`）必须在深度上限停住，
    /// 且链里不出现重复 PID、不出现起点。工程师只测了 3 节点环与 1000 层线性链。
    #[test]
    fn qa_long_cycle_is_cut_by_depth_cap() {
        let n = MAX_ANCESTOR_DEPTH as u32 + 8; // 40 个节点，超过上限
        let ring: Vec<(u32, u32)> = (0..n).map(|i| (1000 + i, 1000 + (i + 1) % n)).collect();
        let chain = ancestor_chain(1000, &ring);
        assert_eq!(chain.len(), MAX_ANCESTOR_DEPTH, "必须在上限截断");
        let mut deduped = chain.clone();
        deduped.sort_unstable();
        deduped.dedup();
        assert_eq!(deduped.len(), chain.len(), "链里不能有重复：{chain:?}");
        assert!(!chain.contains(&1000), "链里不能出现起点：{chain:?}");
        // 环回到链上已有节点（非起点）时也必须停：1234 → 1235 → 1236 → 1235。
        assert_eq!(
            ancestor_chain(1234, &[(1234, 1235), (1235, 1236), (1236, 1235)]),
            vec![1235, 1236]
        );
    }

    /// ISS-03：Job 不带 `KILL_ON_JOB_CLOSE` 时，成员里即使有宿主家族进程也**不**判
    /// `InHostTree`——普通 Job（Windows Terminal / IDE / 任务计划）关闭不会连带收走成员。
    #[test]
    fn job_without_kill_on_close_host_member_is_not_host_tree() {
        let members = vec![7777u32];
        let names = vec![(7777u32, "WorkBuddy.exe".to_string())];
        assert!(job_member_host_risk(&members, &names, false).is_none());
    }

    /// ISS-03：带 `KILL_ON_JOB_CLOSE` 的 Job 成员命中宿主家族 → 判 `InHostTree`。
    #[test]
    fn job_with_kill_on_close_host_member_is_host_tree() {
        let members = vec![7777u32];
        let names = vec![(7777u32, "WorkBuddy.exe".to_string())];
        assert_eq!(
            job_member_host_risk(&members, &names, true),
            Some((7777, "WorkBuddy.exe".to_string()))
        );
    }

    /// ISS-03：PID 复用——父 PID 指向创建时间比本进程更晚的进程，链必须在该项截断。
    #[test]
    fn truncate_reused_ancestors_drops_newer_parent() {
        // 本进程创建时间 1000；链上 4000 创建于 1200（更新 → PID 复用），其后整段截断。
        let chain = vec![4000u32, 400u32];
        let times = vec![Some(1200u64), Some(800u64)];
        assert!(truncate_reused_ancestors(&chain, &times, Some(1000)).is_empty());
    }

    /// ISS-03：创建时间单调的合法祖先链原样保留；取不到时间的项保守保留。
    #[test]
    fn truncate_reused_ancestors_keeps_valid_chain_and_unknown_times() {
        let chain = vec![4000u32, 400u32];
        let times = vec![Some(800u64), Some(600u64)];
        assert_eq!(
            truncate_reused_ancestors(&chain, &times, Some(1000)),
            vec![4000, 400]
        );
        let unknown = vec![None, Some(600u64)];
        assert_eq!(
            truncate_reused_ancestors(&chain, &unknown, Some(1000)),
            vec![4000, 400]
        );
    }
