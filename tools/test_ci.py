import contextlib, http.server, io, json, os, pathlib, re, shlex, shutil, subprocess, sys, tempfile, threading, tomllib, unittest
from unittest import mock

import yaml

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import ci  # noqa: E402


class Filters(unittest.TestCase):
    def test_glob_syntax_matches_githubs(self):
        self.assertTrue(ci.glob_regex('rust/**').match('rust/core/session/src/lib.rs'))
        self.assertTrue(ci.glob_regex('Cargo.*').match('Cargo.lock'))
        self.assertFalse(ci.glob_regex('Cargo.*').match('rust/Cargo.lock'))
        self.assertTrue(ci.glob_regex('!rust/**/*.md'.lstrip('!')).match('rust/core/README.md'))
        self.assertTrue(ci.glob_regex('wip/**').match('wip/faster-checks'))
        self.assertFalse(ci.glob_regex('wip/**').match('main'))

    def test_wip_branches_run_what_main_runs_and_docs_only_runs_nothing(self):
        for key in ci.WORKFLOWS:
            branches, _ = ci.path_filter(ci.WORKFLOWS[key])
            self.assertEqual(branches[0], 'main', key)
            self.assertTrue(ci.branch_matches(branches, 'wip/x'), key)
            self.assertFalse(ci.branch_matches(branches, 'RamazanKara/nj-redesign'), key)
        self.assertEqual(ci.expected('wip/x', ['docs/building.md', 'rust/RELEASE_NOTES.md', 'client/docs/settings.md']), [])
        self.assertEqual(ci.expected('wip/x', ['rust/core/session/src/lib.rs']), ['host', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['client/protocol/core/src/lib.rs']), ['host', 'android', 'macos', 'ios', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['client/protocol/desktop-ui/src/lib.rs']), ['android', 'macos', 'ios', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['client/protocol/android/src/lib.rs']), ['android', 'macos', 'ios', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['client/protocol/build-android.sh']), ['android', 'macos', 'ios', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['client/app/src/main/java/A.java']), ['android', 'tools'])
        self.assertEqual(ci.expected('wip/x', ['tools/dev.py']), ['tools'])
        self.assertEqual(ci.expected('wip/x', ['AGENTS.md']), ['tools'])
        self.assertEqual(ci.expected('wip/x', ['client/AGENTS.md']), ['tools'])
        self.assertEqual(ci.expected('wip/x', ['.agents/skills/merge-pr/SKILL.md']), ['tools'])
        self.assertEqual(ci.expected('feature/x', ['rust/core/session/src/lib.rs']), [])

    def test_main_keeps_its_triggers(self):
        # The lane adds wip/**; main, tags and the path filters stay as they were.
        branches, paths = ci.path_filter('rust-windows.yml')
        self.assertEqual(branches, ['main', 'wip/**'])
        self.assertIn('!rust/**/*.md', paths)
        self.assertIn('!client/docs/**', ci.path_filter('nightjar-android.yml')[1])

    def test_rust_windows_and_macos_cache_keys_stay_aligned(self):
        rw = yaml.safe_load((ci.ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8'))
        key_exprs = []
        for job_name in ('test', 'lint', 'windows'):
            job = rw['jobs'][job_name]
            self.assertIn('-fuse-ld=lld', job['env']['CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS'], job_name)
            steps = job['steps']
            key_idx, key_step = next((i, s) for i, s in enumerate(steps) if s.get('id') == 'rust-cache-key')
            rc_idx, rc_step = next((i, s) for i, s in enumerate(steps) if str(s.get('uses', '')).startswith('Swatinem/rust-cache@'))
            self.assertLess(key_idx, rc_idx, job_name)
            rc_with = rc_step['with']
            self.assertNotIn('restore-keys', rc_with, job_name)
            self.assertNotIn("hashFiles('Cargo.toml')", rc_with['key'], job_name)
            self.assertIn('steps.rust-cache-key.outputs.key', rc_with['key'], job_name)
            m = re.search(r'python -c "([^"]+)"', key_step['run'])
            self.assertIsNotNone(m, f'{job_name}: missing python -c snippet in rust-cache-key')
            key_exprs.append(m.group(1))
            sh_key_idx, sh_key_step = next((i, s) for i, s in enumerate(steps) if s.get('id') == 'shader-cache-key')
            sh_idx, sh_restore = next((i, s) for i, s in enumerate(steps) if s.get('id') == 'shader-cache')
            self.assertLess(sh_key_idx, sh_idx, job_name)
            self.assertIn('shader-cache', sh_restore['with']['path'], job_name)
            self.assertEqual(sh_restore['with']['key'], 'rust-shaders-v2-${{ steps.shader-cache-key.outputs.key }}', job_name)
            if job_name == 'windows':
                self.assertIn("SIGNPATH_ENABLED != 'true'", key_step['if'])
                self.assertIn("SIGNPATH_ENABLED != 'true'", rc_step['if'])
                self.assertIn("SIGNPATH_ENABLED != 'true'", sh_key_step['if'])
                self.assertIn("SIGNPATH_ENABLED != 'true'", sh_restore['if'])
        # All three jobs compute the exact same normalized digest.
        self.assertEqual(len(set(key_exprs)), 1)
        expr = key_exprs[0]
        with tempfile.TemporaryDirectory() as td:
            tmp = pathlib.Path(td)
            cargo_text = (ci.ROOT / 'Cargo.toml').read_text(encoding='utf-8')
            toolchain_text = (ci.ROOT / 'rust-toolchain.toml').read_text(encoding='utf-8')
            (tmp / 'Cargo.toml').write_text(cargo_text, encoding='utf-8')
            (tmp / 'rust-toolchain.toml').write_text(toolchain_text, encoding='utf-8')

            def run_key():
                out = subprocess.run([sys.executable, '-c', expr], cwd=tmp, capture_output=True, text=True, check=True)
                digest = out.stdout.strip()
                self.assertRegex(digest, r'^[0-9a-f]{16}$')
                return digest

            base = run_key()
            # Version bumps (bump.py) must not invalidate the Swatinem/rust-cache restore prefix.
            bumped = re.sub(r'(?m)^version = "[^"]+"$', 'version = "99.0.0-rc.1"', cargo_text, count=1)
            self.assertNotEqual(bumped, cargo_text)
            (tmp / 'Cargo.toml').write_text(bumped, encoding='utf-8')
            self.assertEqual(run_key(), base)
            # Profile edits must rotate the cache prefix.
            profile_changed = cargo_text.replace('lto = "thin"', 'lto = "fat"', 1)
            self.assertNotEqual(profile_changed, cargo_text)
            (tmp / 'Cargo.toml').write_text(profile_changed, encoding='utf-8')
            self.assertNotEqual(run_key(), base)
            # Toolchain edits must also rotate the cache prefix.
            (tmp / 'Cargo.toml').write_text(cargo_text, encoding='utf-8')
            (tmp / 'rust-toolchain.toml').write_text(toolchain_text.replace('1.98.1', '1.99.0', 1), encoding='utf-8')
            self.assertNotEqual(run_key(), base)
        for wf_path in ('.github/workflows/nightjar-ios.yml', 'client/.github/workflows/ios.yml'):
            text = (ci.ROOT / wf_path).read_text(encoding='utf-8')
            for line in text.splitlines():
                if 'key: ios-media-' in line:
                    self.assertIn('ios-deps.sh', line, f'{wf_path}: {line}')
                    self.assertIn('metal-command-queue.patch', line, f'{wf_path}: {line}')

    def test_rust_windows_web_lint_job_is_parallel_and_blocks_publish(self):
        rw = yaml.safe_load((ci.ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8'))
        jobs = rw['jobs']
        self.assertIn('test', jobs)
        self.assertIn('lint', jobs)
        self.assertIn('web-lint', jobs)

        lint_job = jobs['lint']
        web_job = jobs['web-lint']
        self.assertEqual(lint_job['runs-on'], 'windows-2022')
        self.assertEqual(web_job['runs-on'], 'ubuntu-24.04')
        self.assertEqual(web_job['needs'], lint_job['needs'])
        self.assertEqual(web_job['if'], lint_job['if'])

        # Windows-only release tests remain in lint; web console checks moved to web-lint.
        lint_runs = '\n'.join(s.get('run', '') for s in lint_job['steps'])
        self.assertIn('python tools/dev.py test-suite rust/release', lint_runs)
        self.assertFalse(any(str(s.get('uses', '')).startswith('actions/setup-node@') for s in lint_job['steps']))
        self.assertFalse(any(s.get('name') == 'Check the web console' for s in lint_job['steps']))

        node_step = next(s for s in web_job['steps'] if str(s.get('uses', '')).startswith('actions/setup-node@'))
        self.assertEqual(node_step['with']['cache-dependency-path'], 'rust/web/package-lock.json')
        web_step = next(s for s in web_job['steps'] if s.get('name') == 'Check the web console')
        self.assertEqual(web_step['working-directory'], 'rust/web')
        for cmd in ('npm ci --no-audit --no-fund', 'npm run check', 'node --test "*.test.mjs"', 'npm run build'):
            self.assertIn(cmd, web_step['run'])

        # SignPath wait loop still watches exact job names test and lint.
        wait_step = next(s for s in jobs['windows']['steps'] if s.get('name') == 'Wait for tests and clippy')
        self.assertIn('.name == "test" or .name == "lint"', wait_step['run'])

        # rc, certum, and publish all require web-lint to pass.
        for downstream in ('rc', 'certum', 'publish'):
            self.assertIn('web-lint', jobs[downstream]['needs'], downstream)
            self.assertIn("needs.web-lint.result == 'success'", jobs[downstream]['if'], downstream)

    def test_rust_windows_skips_package_job_on_code_only_pr_and_wip(self):
        rw = yaml.safe_load((ci.ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8'))
        jobs = rw['jobs']
        self.assertIn('changes', jobs)
        changes = jobs['changes']
        self.assertEqual(changes['runs-on'], 'ubuntu-24.04')
        self.assertEqual(changes['permissions'], {'contents': 'read'})
        self.assertIn("github.event_name == 'pull_request'", changes['if'])
        self.assertIn("startsWith(github.ref, 'refs/heads/wip/')", changes['if'])
        self.assertIn("!inputs.notes", changes['if'])
        self.assertEqual(changes['outputs']['package'], '${{ steps.detect.outputs.package }}')

        # test, lint, and web-lint keep exact names and start immediately without waiting on changes.
        for fast_job in ('test', 'lint', 'web-lint'):
            self.assertEqual(jobs[fast_job]['needs'], 'tag', fast_job)

        # windows runs on main, tags, workflow_dispatch, failed changes, or when package == 'true'.
        windows = jobs['windows']
        self.assertEqual(windows['needs'], ['tag', 'changes'])
        for clause in (
            '!cancelled()',
            "needs.tag.result != 'failure'",
            '!needs.tag.outputs.run',
            '!inputs.notes',
            "needs.changes.result != 'success' || needs.changes.outputs.package == 'true'",
        ):
            self.assertIn(clause, windows['if'])

        # Downstream release/signing jobs remain properly gated.
        self.assertIn("github.ref == 'refs/heads/main'", jobs['rc']['if'])
        self.assertIn("vars.CERTUM_SIGNING == 'true'", jobs['certum']['if'])
        self.assertIn("needs.certum.result == 'success'", jobs['publish']['if'])

        detect = next(s for s in changes['steps'] if s.get('id') == 'detect')
        script = detect['run'].split("python3 - <<'PY'\n", 1)[1].rsplit('\nPY', 1)[0]
        detect_code = compile(script, '<rust-windows-detect>', 'exec')
        with tempfile.TemporaryDirectory() as td:
            repo = pathlib.Path(td) / 'repo'
            repo.mkdir()
            out_file = pathlib.Path(td) / 'github_output.txt'
            _git(repo, 'init', '-q', '-b', 'main')
            (repo / 'rust/core/session/src').mkdir(parents=True)
            (repo / 'rust/core/session/src/lib.rs').write_text('pub fn a() {}\n', encoding='utf-8')
            _git(repo, 'add', '-A')
            _git(repo, 'commit', '-q', '-m', 'base')
            main_sha = _git(repo, 'rev-parse', 'HEAD')
            _git(repo, 'update-ref', 'refs/remotes/origin/main', main_sha)

            def run_detect(event_name, pr_base='', push_before='', via_subprocess=False):
                out_file.write_text('', encoding='utf-8')
                env = dict(os.environ, EVENT_NAME=event_name, PR_BASE=pr_base,
                           PUSH_BEFORE=push_before, GITHUB_OUTPUT=str(out_file))
                if via_subprocess:
                    res = subprocess.run([sys.executable, '-c', script], cwd=repo,
                                         env=env, capture_output=True, text=True, check=True)
                    stdout = res.stdout
                else:
                    buf = io.StringIO()
                    prev_cwd = pathlib.Path.cwd()
                    try:
                        os.chdir(repo)
                        with mock.patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(buf):
                            exec(detect_code, {'__name__': '__main__'})
                    finally:
                        os.chdir(prev_cwd)
                    stdout = buf.getvalue()
                data = dict(line.split('=', 1) for line in out_file.read_text(encoding='utf-8').splitlines() if '=' in line)
                return data['package'], stdout

            # Code-only PR skips windows (run one case via subprocess to verify script startup too).
            _git(repo, 'checkout', '-q', '-b', 'wip/code')
            for rel in ('rust/core/session/src/lib.rs', 'rust/host/src/app.rs',
                        'rust/web/src/App.tsx', 'client/protocol/core/src/lib.rs'):
                p = repo / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text('// code change\n', encoding='utf-8')
            _git(repo, 'add', '-A')
            _git(repo, 'commit', '-q', '-m', 'code only')
            code_sha = _git(repo, 'rev-parse', 'HEAD')
            self.assertEqual(run_detect('pull_request', pr_base=main_sha, via_subprocess=True)[0], 'false')
            self.assertEqual(run_detect('push', push_before=main_sha)[0], 'false')
            # Brand-new wip branch (all-zero before SHA) falls back to origin/main merge-base.
            self.assertEqual(run_detect('push', push_before='0' * 40)[0], 'false')
            # Missing base commit fails safe to building windows.
            self.assertEqual(run_detect('pull_request', pr_base='deadbeef' * 5)[0], 'true')

            # Packaging/driver/setup/service/release/asset/workflow paths all trigger windows.
            for rel in (
                'rust/setup/src/main.rs',
                'rust/service/src/main.rs',
                'rust/service.ps1',
                'rust/drivers/rubylight-vdisplay/lib.rs',
                'rust/build.ps1',
                'rust/release/check.ps1',
                'rust/assets/package/icon.ico',
                'rust/vulkan-layer/src/lib.rs',
                'rust/mcp/src/main.rs',
                'rust/tools/build_ffmpeg.sh',
                'rust/tests/collect_environment.ps1',
                'rust/windows/abi/include/nvEncodeAPI.h',
                'rust/codec-patches/pyrowave/0001.patch',
                'rust/compatibility/list.json',
                'third-party/foo.h',
                '.cargo/config.toml',
                '.signpath/binaries.xml',
                '.github/actions/setup-windows-rust/action.yml',
                '.github/workflows/rust-windows.yml',
                'Cargo.toml',
                'Cargo.lock',
                'rust-toolchain.toml',
            ):
                # Every packaging input must also pass the outer push/PR path filter.
                for event in ('push', 'pull_request'):
                    outer_paths = (rw.get('on') or rw[True])[event]['paths']
                    self.assertTrue(ci.triggers(outer_paths, [rel]), f'{event} paths miss packaging input {rel}')
                with self.subTest(path=rel):
                    _git(repo, 'checkout', '-q', '-B', 'wip/pkg', code_sha)
                    p = repo / rel
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_text('changed\n', encoding='utf-8')
                    _git(repo, 'add', '-A')
                    _git(repo, 'commit', '-q', '-m', f'touch {rel}')
                    pkg_sha = _git(repo, 'rev-parse', 'HEAD')
                    self.assertEqual(run_detect('pull_request', pr_base=main_sha)[0], 'true')
                    self.assertEqual(run_detect('push', push_before=code_sha)[0], 'true')
                    self.assertEqual(run_detect('push', push_before='0' * 40)[0], 'true')
                    if rel == 'rust/setup/src/main.rs':
                        # Multi-commit wip/** push: follow-up code-only commit after cancel-in-progress
                        # still diffs against merge-base(origin/main, HEAD), so packaging stays detected.
                        followup = repo / 'rust/core/session/src/lib.rs'
                        followup.write_text('// followup code-only edit\n', encoding='utf-8')
                        _git(repo, 'add', '-A')
                        _git(repo, 'commit', '-q', '-m', 'followup code only')
                        self.assertEqual(run_detect('push', push_before=pkg_sha)[0], 'true')
                        # Fallback to push_before when origin/main is absent.
                        _git(repo, 'update-ref', '-d', 'refs/remotes/origin/main')
                        self.assertEqual(run_detect('push', push_before=pkg_sha)[0], 'false')
                        self.assertEqual(run_detect('push', push_before=code_sha)[0], 'true')
                        self.assertEqual(run_detect('push', push_before='0' * 40)[0], 'true')
                        _git(repo, 'update-ref', 'refs/remotes/origin/main', main_sha)

    def test_developer_tools_watches_workflows_and_caches_pip(self):
        dt = yaml.safe_load((ci.ROOT / '.github/workflows/developer-tools.yml').read_text(encoding='utf-8'))
        on = dt.get('on') or dt[True]
        for event in ('push', 'pull_request'):
            self.assertIn('.github/workflows/*.yml', on[event]['paths'], event)
        py_step = next(s for s in dt['jobs']['checks']['steps']
                       if str(s.get('uses', '')).startswith('actions/setup-python@'))
        self.assertEqual(py_step['with']['cache'], 'pip')
        self.assertEqual(py_step['with']['cache-dependency-path'], 'tools/requirements-test.txt')

    def test_nightjar_macos_outer_triggers_and_large_diff_kosmickrisp_filter(self):
        mac = yaml.safe_load((ci.ROOT / '.github/workflows/nightjar-macos.yml').read_text(encoding='utf-8'))
        on = mac.get('on') or mac[True]
        for event in ('push', 'pull_request'):
            self.assertIn('rust/codec-patches/pyrowave/**', on[event]['paths'], event)
        filter_step = next(s for s in mac['jobs']['changes']['steps'] if s.get('id') == 'filter')
        run_script = filter_step['run']
        # Must never pipe `echo "$changed" | grep -Eq` under `set -euo pipefail` (SIGPIPE 141 on >64KB diffs).
        self.assertNotIn('echo "$changed" | grep', run_script)
        self.assertIn('<<< "$changed"', run_script)
        m = re.search(r"if (grep -Eq '[^']+' <<< \"\$changed\"); then", run_script)
        self.assertIsNotNone(m, 'missing here-string grep check in nightjar-macos.yml')
        bash = shutil.which('bash')
        if os.name == 'nt':
            # Avoid Windows System32\bash.exe (WSL launcher) which lacks stdin/path parity with CI Bash.
            git_bash = pathlib.Path(os.environ.get('ProgramFiles', r'C:\Program Files')) / 'Git/bin/bash.exe'
            bash = str(git_bash) if git_bash.is_file() else None
        if bash:
            # Reproduce Astra's >160 KB changed-file list with a matching path on line 1.
            big_changed = '\n'.join(
                ['rust/codec-patches/pyrowave/0001-metal.patch']
                + [f'client/app/src/main/java/com/limelight/pkg{i:04d}/SomeLongFileName{i:04d}.java' for i in range(2500)]
            )
            self.assertGreater(len(big_changed.encode('utf-8')), 160_000)
            res = subprocess.run(
                [bash, '-c', f'set -euo pipefail; changed="$(cat)"; if {m.group(1)}; then echo true; else echo false; fi'],
                input=big_changed, capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(res.stdout.strip(), 'true')

    def test_rust_windows_shader_cache_key_tracks_d3dcompiler_metadata(self):
        rw = yaml.safe_load((ci.ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8'))
        exprs = []
        for job_name in ('test', 'lint', 'windows'):
            steps = rw['jobs'][job_name]['steps']
            key_idx, key_step = next((i, s) for i, s in enumerate(steps) if s.get('id') == 'shader-cache-key')
            restore_idx, restore_step = next((i, s) for i, s in enumerate(steps) if s.get('id') == 'shader-cache')
            self.assertLess(key_idx, restore_idx, job_name)
            self.assertEqual(restore_step['with']['key'], 'rust-shaders-v2-${{ steps.shader-cache-key.outputs.key }}', job_name)
            m = re.search(r'python -c "([^"]+)"', key_step['run'])
            self.assertIsNotNone(m, f'{job_name}: missing python -c snippet in shader-cache-key')
            exprs.append(m.group(1))
            if job_name == 'windows':
                self.assertEqual(key_step['if'], "env.SIGNPATH_ENABLED != 'true'")
                self.assertEqual(restore_step['if'], "env.SIGNPATH_ENABLED != 'true'")
        self.assertEqual(len(set(exprs)), 1)
        expr = exprs[0]
        self.assertIn(r'C:\Windows', expr)
        self.assertIn('d3dcompiler_47.dll', expr)
        with tempfile.TemporaryDirectory() as td:
            tmp = pathlib.Path(td)
            files = (
                'rust/windows/abi/src/shaders/color.hlsl',
                'rust/windows/abi/src/shaders/rtx_video.hlsl',
                'rust/windows/abi/build_shaders.rs',
            )
            for rel in files:
                p = tmp / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(f'// {rel}\n', encoding='utf-8')
            sysroot = tmp / 'Windows'
            dll = sysroot / 'System32' / 'd3dcompiler_47.dll'
            dll.parent.mkdir(parents=True)
            dll.write_bytes(b'dll-v1')
            os.utime(dll, ns=(1_700_000_000_000_000_000, 1_700_000_000_000_000_000))

            def run_key(system_root):
                # Strip case-insensitive SystemRoot/SYSTEMROOT before applying override on Windows.
                env = {k: v for k, v in os.environ.items() if k.lower() != 'systemroot'}
                if system_root is not None:
                    env['SystemRoot'] = str(system_root)
                out = subprocess.run([sys.executable, '-c', expr], cwd=tmp, env=env,
                                     capture_output=True, text=True, check=True)
                digest = out.stdout.strip()
                self.assertRegex(digest, r'^[0-9a-f]{16}$')
                return digest

            base = run_key(sysroot)
            for rel in files:
                p = tmp / rel
                orig = p.read_text(encoding='utf-8')
                p.write_text(orig + '// edit\n', encoding='utf-8')
                self.assertNotEqual(run_key(sysroot), base, rel)
                p.write_text(orig, encoding='utf-8')
            # Same contents/size, different mtime -> cache key must rotate.
            os.utime(dll, ns=(1_700_000_000_000_000_000, 1_700_000_001_000_000_000))
            self.assertNotEqual(run_key(sysroot), base)
            # Same mtime, different size -> cache key must rotate.
            dll.write_bytes(b'dll-v1-longer')
            os.utime(dll, ns=(1_700_000_000_000_000_000, 1_700_000_000_000_000_000))
            self.assertNotEqual(run_key(sysroot), base)
            # Missing DLL falls back to unavailable marker without error.
            dll.unlink()
            missing = run_key(sysroot)
            self.assertNotEqual(missing, base)
            # Empty SystemRoot falls back to C:\Windows (matches explicit C:\Windows when present, else unavailable).
            expected_default = (
                run_key(r'C:\Windows')
                if pathlib.Path(r'C:\Windows\System32\d3dcompiler_47.dll').is_file()
                else missing
            )
            self.assertEqual(run_key(''), expected_default)

    def test_android_and_macos_workflows_avoid_redundant_rust_builds(self):
        build_android = (ci.ROOT / 'client/protocol/build-android.sh').read_text(encoding='utf-8')
        cargo_lines = [
            line.strip() for line in build_android.splitlines()
            if line.strip().startswith(('cargo nextest run', 'cargo test --doc', 'cargo test '))
        ]
        self.assertEqual(len(cargo_lines), 3, cargo_lines)
        for line in cargo_lines:
            self.assertIn('--exclude nightjar-webos', line)
            self.assertIn('--exclude nightjar-desktop-usb', line)

        def pkg_list(cmd):
            tokens = shlex.split(cmd)
            return [tokens[i + 1] for i, tok in enumerate(tokens[:-1]) if tok == '-p']

        for wf_path in ('.github/workflows/nightjar-android.yml', 'client/.github/workflows/android.yml'):
            wf = yaml.safe_load((ci.ROOT / wf_path).read_text(encoding='utf-8'))
            desktop_steps = wf['jobs']['desktop']['steps']
            first = next(s for s in desktop_steps if s.get('name') == 'Test and lint the desktop client')
            pq = next(s for s in desktop_steps if s.get('name') == 'Test the PQ present pass')
            self.assertEqual(first['env']['NIGHTJAR_REQUIRE_GLSLANG'], '1', wf_path)
            first_line = next(l for l in first['run'].splitlines() if 'cargo nextest run' in l)
            pq_line = next(l for l in pq['run'].splitlines() if 'cargo nextest run' in l)
            for line in (first_line, pq_line):
                self.assertIn('--config profile.dev.package.nightjar-desktop-ui.opt-level=1', line, wf_path)
            first_pkgs = pkg_list(first_line)
            pq_pkgs = pkg_list(pq_line)
            self.assertIn('nightjar-webos', first_pkgs, wf_path)
            self.assertIn('nightjar-desktop-usb', first_pkgs, wf_path)
            self.assertEqual(pq_pkgs, first_pkgs, wf_path)
            self.assertIn('--run-ignored ignored-only', pq_line, wf_path)
            self.assertIn("package(nightjar-desktop-media) & test(pq_present)", pq_line, wf_path)

        for wf_path in ('.github/workflows/nightjar-macos.yml', 'client/.github/workflows/macos.yml'):
            wf = yaml.safe_load((ci.ROOT / wf_path).read_text(encoding='utf-8'))
            step = next(s for s in wf['jobs']['desktop']['steps']
                        if s.get('name') == 'Test and lint against the bundled media libraries')
            darwin_line = next(l for l in step['run'].splitlines()
                               if 'cargo nextest run' in l and '-p nightjar-core' in l and '-p rubylight-traverse' in l)
            self.assertIn('--lib', shlex.split(darwin_line), wf_path)

    def test_ci_checkouts_skip_unused_submodules_and_use_blobless_change_detection(self):
        for wf_path in ('.github/workflows/nightjar-android.yml', 'client/.github/workflows/android.yml'):
            wf = yaml.safe_load((ci.ROOT / wf_path).read_text(encoding='utf-8'))
            for job_name in ('build', 'lint', 'unit-tests', 'native'):
                checkout = next(s for s in wf['jobs'][job_name]['steps']
                                if str(s.get('uses', '')).startswith('actions/checkout@'))
                self.assertNotIn('submodules', checkout.get('with', {}), f'{wf_path}:{job_name}')
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        android_checkout = next(s for s in release['jobs']['android']['steps']
                                if str(s.get('uses', '')).startswith('actions/checkout@'))
        self.assertNotIn('submodules', android_checkout.get('with', {}))

        for wf_path in ('.github/workflows/rust-windows.yml', '.github/workflows/nightjar-macos.yml'):
            wf = yaml.safe_load((ci.ROOT / wf_path).read_text(encoding='utf-8'))
            checkout = next(s for s in wf['jobs']['changes']['steps']
                            if str(s.get('uses', '')).startswith('actions/checkout@'))
            self.assertEqual(checkout['with']['fetch-depth'], 0, wf_path)
            self.assertEqual(checkout['with']['filter'], 'blob:none', wf_path)


class Watch(unittest.TestCase):
    def runs(self, *items):
        return json.dumps([dict(databaseId=i, workflowName=name, headSha='abc', status=status, conclusion=conclusion,
                                event=event, url=f'https://x/{i}', createdAt='2026-11-18T00:00:00Z',
                                updatedAt='2026-11-18T00:10:00Z') for i, (name, status, conclusion, event) in enumerate(items)])

    def main(self, gh_outputs, *argv):
        calls = []

        def gh(*args, check=True):
            calls.append(args)
            if args[0] == 'run' and args[1] == 'list':
                return gh_outputs.pop(0) if len(gh_outputs) > 1 else gh_outputs[0]
            if args[0] == 'run' and args[1] == 'view':
                return json.dumps(dict(jobs=[dict(name='lint', conclusion='failure'), dict(name='test', conclusion='success')]))
            return ''
        out = io.StringIO()
        with mock.patch.object(ci, 'gh', side_effect=gh), mock.patch.object(ci, 'remote_head', return_value='abc'), \
                mock.patch.object(ci, 'branch_files', getattr(ci.branch_files, 'return_value', None) and ci.branch_files
                                  or mock.Mock(return_value=['rust/core/session/src/lib.rs'])), \
                mock.patch.object(ci.time, 'sleep'), contextlib.redirect_stdout(out):
            code = ci.main(['wip/x', '--poll', '0', *(['--settle', '0'] if '--settle' not in argv else []), *argv])
        return code, out.getvalue(), calls

    def test_passed_runs_exit_zero(self):
        code, out, _ = self.main([self.runs(('Rubylight Windows', 'in_progress', '', 'push'),
                                            ('Developer workflow checks', 'completed', 'success', 'push')),
                                  self.runs(('Rubylight Windows', 'completed', 'success', 'push'),
                                            ('Developer workflow checks', 'completed', 'success', 'push'))])
        self.assertEqual(code, 0, out)
        self.assertIn('Rubylight Windows            success', out)

    def test_a_failed_run_names_its_jobs(self):
        code, out, _ = self.main([self.runs(('Rubylight Windows', 'completed', 'failure', 'push'))])
        self.assertEqual(code, 1)
        self.assertIn('failed job: lint', out)
        self.assertNotIn('failed job: test', out)

    def test_no_run_says_how_to_start_one(self):
        code, out, _ = self.main(['[]'])
        self.assertEqual(code, 2)
        self.assertIn('--dispatch host', out)

    def test_dispatch_starts_the_workflows_and_watches_only_the_new_runs(self):
        earlier = ('Nightjar Android', 'completed', 'failure', 'workflow_dispatch')
        code, out, calls = self.main([self.runs(earlier),  # before dispatching: an earlier dispatch
                                      self.runs(earlier),  # the new run has not appeared yet
                                      self.runs(earlier, ('Nightjar Android', 'completed', 'success', 'workflow_dispatch'))],
                                     '--dispatch', 'android', '--settle', '5')
        self.assertIn(('workflow', 'run', 'nightjar-android.yml', '--ref', 'wip/x'), calls)
        self.assertEqual(code, 0, out)
        self.assertNotIn('failure', out)

    def test_an_expected_workflow_that_did_not_run_is_no_pass(self):
        with mock.patch.object(ci, 'branch_files', return_value=['rust/core/session/src/lib.rs', 'tools/dev.py']):
            code, out, _ = self.main([self.runs(('Developer workflow checks', 'completed', 'success', 'push'))])
        self.assertEqual(code, 2, out)
        self.assertIn('Not started: Rubylight Windows', out)

    def test_an_unpushed_branch_pushes_nothing(self):
        out = io.StringIO()
        with mock.patch.object(ci, 'remote_head', return_value=None), mock.patch.object(ci, 'gh') as gh, \
                contextlib.redirect_stdout(out):
            self.assertEqual(ci.main(['wip/none']), 2)
        gh.assert_not_called()
        self.assertIn('push it first', out.getvalue())


def _split_shell_clauses(script):
    text = script.replace('\r\n', '\n').replace('\\\n', ' ')
    clauses, buf = [], []
    quote, escape, i, n = None, False, 0, len(text)
    while i < n:
        ch = text[i]
        if escape:
            buf.append(ch)
            escape = False
            i += 1
            continue
        if quote:
            if ch == '\\' and quote == '"':
                escape = True
            elif ch == quote:
                quote = None
            buf.append(ch)
            i += 1
            continue
        if ch in ("'", '"'):
            quote = ch
            buf.append(ch)
            i += 1
        elif ch == '\\':
            escape = True
            buf.append(ch)
            i += 1
        elif ch == '#' and (not buf or buf[-1].isspace()):
            while i < n and text[i] != '\n':
                i += 1
        elif ch in ('\n', ';'):
            clauses.append(''.join(buf))
            buf.clear()
            i += 1
        elif text[i:i + 2] in ('&&', '||'):
            clauses.append(''.join(buf))
            buf.clear()
            i += 2
        else:
            buf.append(ch)
            i += 1
    if buf:
        clauses.append(''.join(buf))
    return clauses


def _has_doctestable_lib(pkg_dir, pkg_toml):
    lib = pkg_toml.get('lib') or {}
    if lib.get('doctest') is False:
        return False
    crate_types = lib.get('crate-type') or []
    if crate_types and all(ct in ('cdylib', 'staticlib') for ct in crate_types):
        return False
    lib_path = pkg_dir / (lib.get('path') or 'src/lib.rs')
    return lib_path.is_file()


def _cargo_manifest_packages(manifest_path):
    manifest = tomllib.loads(manifest_path.read_text(encoding='utf-8'))
    base = manifest_path.parent
    ws = manifest.get('workspace')
    if ws is None:
        pkg = manifest.get('package', {})
        name = pkg.get('name')
        return ({name: _has_doctestable_lib(base, manifest)} if name else {}), ([name] if name else [])
    members = ws.get('members') or []
    member_dirs = []
    for pattern in members:
        if any(ch in pattern for ch in ('*', '?', '[')):
            member_dirs.extend(sorted(p for p in base.glob(pattern) if (p / 'Cargo.toml').is_file()))
        else:
            member_dirs.append(base / pattern)
    packages = {}
    dir_to_name = {}
    for directory in member_dirs:
        cargo_toml = directory / 'Cargo.toml'
        if not cargo_toml.is_file():
            continue
        pkg = tomllib.loads(cargo_toml.read_text(encoding='utf-8'))
        name = pkg.get('package', {}).get('name')
        if name:
            packages[name] = _has_doctestable_lib(directory, pkg)
            dir_to_name[directory.resolve()] = name
    default_members = ws.get('default-members')
    if default_members is not None:
        defaults = [dir_to_name[(base / m).resolve()] for m in default_members if (base / m).resolve() in dir_to_name]
    else:
        defaults = list(packages)
    return packages, defaults


def _find_manifest(cwd, manifest_arg):
    if manifest_arg:
        return (cwd / manifest_arg).resolve()
    current = cwd.resolve()
    while True:
        candidate = current / 'Cargo.toml'
        if candidate.is_file():
            return candidate
        if current.parent == current:
            raise FileNotFoundError(f'No Cargo.toml found from {cwd}')
        current = current.parent


def _workflow_doctest_violations(workflow_data, workflow_name, root):
    violations = []
    wf_cwd = (workflow_data.get('defaults') or {}).get('run', {}).get('working-directory', '')
    for job_name, job in (workflow_data.get('jobs') or {}).items():
        if not isinstance(job, dict):
            continue
        job_cwd = (job.get('defaults') or {}).get('run', {}).get('working-directory', wf_cwd)
        for idx, step in enumerate(job.get('steps') or [], start=1):
            if not isinstance(step, dict) or not isinstance(step.get('run'), str):
                continue
            step_cwd = step.get('working-directory', job_cwd)
            cwd = (root / step_cwd).resolve() if step_cwd else root.resolve()
            step_label = step.get('name') or f'step #{idx}'
            for clause in _split_shell_clauses(step['run']):
                stripped = clause.strip().lstrip('(').strip()
                if not stripped:
                    continue
                try:
                    tokens = shlex.split(stripped)
                except ValueError:
                    tokens = stripped.split()
                if not tokens:
                    continue
                if tokens[0] == 'cd' and len(tokens) >= 2 and not tokens[1].startswith('-'):
                    target = tokens[1]
                    if not target.startswith(('$', '~')):
                        cwd = (cwd / target).resolve()
                    continue
                if tokens[0] != 'cargo':
                    continue
                sub_idx = 2 if len(tokens) > 1 and tokens[1].startswith('+') else 1
                if len(tokens) <= sub_idx + 1 or tokens[sub_idx] != 'test' or '--doc' not in tokens[sub_idx + 1:]:
                    continue
                manifest_arg, pkg_args, exclude_args, workspace_flag = None, [], [], False
                i = sub_idx + 1
                while i < len(tokens):
                    tok = tokens[i]
                    if tok == '--':
                        break
                    if tok == '--manifest-path' and i + 1 < len(tokens):
                        manifest_arg = tokens[i + 1]
                        i += 2
                        continue
                    if tok.startswith('--manifest-path='):
                        manifest_arg = tok.split('=', 1)[1]
                    elif tok in ('-p', '--package') and i + 1 < len(tokens):
                        pkg_args.append(tokens[i + 1])
                        i += 2
                        continue
                    elif tok.startswith(('--package=', '-p=')):
                        pkg_args.append(tok.split('=', 1)[1])
                    elif tok == '--exclude' and i + 1 < len(tokens):
                        exclude_args.append(tokens[i + 1])
                        i += 2
                        continue
                    elif tok.startswith('--exclude='):
                        exclude_args.append(tok.split('=', 1)[1])
                    elif tok in ('--workspace', '--all'):
                        workspace_flag = True
                    i += 1
                manifest_path = _find_manifest(cwd, manifest_arg)
                packages, defaults = _cargo_manifest_packages(manifest_path)
                if pkg_args:
                    targets = pkg_args
                elif workspace_flag:
                    targets = [p for p in packages if p not in exclude_args]
                else:
                    targets = [p for p in defaults if p not in exclude_args]
                if targets and not any(packages.get(t, False) for t in targets):
                    violations.append(
                        f'{workflow_name} job={job_name} step="{step_label}": '
                        f'cargo test --doc targets bin-only/non-doctest crate(s) {targets} ({stripped})'
                    )
    return violations


class WorkflowDoctests(unittest.TestCase):
    def test_no_workflow_runs_cargo_doc_on_bin_only_crates(self):
        workflows_dir = ci.ROOT / '.github' / 'workflows'
        violations = []
        for path in sorted(workflows_dir.glob('*.yml')):
            data = yaml.safe_load(path.read_text(encoding='utf-8')) or {}
            violations.extend(_workflow_doctest_violations(data, path.name, ci.ROOT))
        self.assertEqual(violations, [], '\n'.join(violations))

    def test_bin_only_doctest_detector_catches_desktop_only_and_allows_mixed_lib_targets(self):
        bad_wf = yaml.safe_load("""
defaults:
  run:
    working-directory: client
jobs:
  desktop:
    steps:
      - name: Test and lint the desktop client
        run: |
          cd protocol
          cargo test --doc -p nightjar-desktop --locked
""")
        bad = _workflow_doctest_violations(bad_wf, 'synthetic.yml', ci.ROOT)
        self.assertEqual(len(bad), 1, bad)
        self.assertIn('nightjar-desktop', bad[0])

        ok_wf = yaml.safe_load("""
jobs:
  desktop:
    defaults:
      run:
        working-directory: client/protocol
    steps:
      - name: Mixed lib and bin targets plus lib manifest
        run: |
          cargo test --doc --locked -p nightjar-desktop -p nightjar-core -p nightjar-policy
          cargo test --doc --locked --manifest-path core/Cargo.toml
""")
        self.assertEqual(_workflow_doctest_violations(ok_wf, 'synthetic-ok.yml', ci.ROOT), [])


class NightjarPlayWorkflow(unittest.TestCase):
    def test_release_calls_play_workflow_for_ci_published_non_prereleases(self):
        client_wf = ci.ROOT / 'client' / '.github' / 'workflows'
        play = yaml.safe_load((client_wf / 'play.yml').read_text(encoding='utf-8'))
        release = yaml.safe_load((client_wf / 'release.yml').read_text(encoding='utf-8'))

        # PyYAML 1.1 parses bare `on:` as boolean True.
        play_on = play.get('on') or play.get(True)
        self.assertIn('workflow_call', play_on)
        call_inputs = play_on['workflow_call']['inputs']
        self.assertEqual(set(call_inputs), {'tag', 'check_only', 'track'})
        self.assertTrue(call_inputs['tag']['required'])
        upload_if = play['jobs']['upload']['if']
        self.assertNotIn("github.event_name == 'workflow_call'", upload_if)
        self.assertIn("github.workflow == 'Google Play'", upload_if)
        self.assertIn("!github.event.release.prerelease", upload_if)
        self.assertIn("!contains(inputs.tag, '-')", upload_if)
        self.assertIn("'-rc.'", upload_if)

        release_job = release['jobs']['release']
        self.assertIn('published', release_job['outputs'])
        play_job = release['jobs']['play']
        self.assertEqual(play_job['uses'], './.github/workflows/play.yml')
        self.assertEqual(play_job['secrets'], 'inherit')
        self.assertEqual(play_job['needs'], ['preflight', 'release'])
        self.assertIn("needs.release.outputs.published == 'true'", play_job['if'])
        self.assertIn("!contains(needs.preflight.outputs.version, '-')", play_job['if'])


class MirrorAndReleaseWorkflows(unittest.TestCase):
    def _apple_retry(self, workflow_path, *, release_build):
        workflow = yaml.safe_load((ci.ROOT / workflow_path).read_text(encoding='utf-8'))
        step, = workflow['jobs']['retry']['steps']
        self.assertEqual(step['shell'], 'python')
        self.assertEqual(workflow['permissions'], {'actions': 'write', 'checks': 'read'})
        if not release_build:
            trigger = (workflow.get('on') or workflow[True])['workflow_run']
            self.assertEqual(trigger, dict(workflows=['Nightjar macOS', 'Nightjar iOS'],
                                           branches=['main'], types=['completed']))
            gate = workflow['jobs']['retry']['if']
            self.assertIn("github.event.workflow_run.event == 'push'", gate)
            self.assertIn("github.event.workflow_run.conclusion == 'failure'", gate)
            self.assertIn("github.event.workflow_run.head_repository.full_name == github.repository", gate)
        run = dict(id=42, workflow_id=99, event='workflow_dispatch' if release_build else 'push',
                   head_branch='main', run_attempt=1,
                   conclusion='failure', html_url='https://example.org/run')
        mac = dict(id=7, name='desktop-macos-universal', conclusion='cancelled',
                   runner_name='', steps=[], labels=['macos-26'])
        ios = dict(mac, id=8, name='ios', labels=['xcode-27'])
        message = 'The job was not acquired by Runner of type hosted even after multiple attempts'

        def replay(*jobs, annotation=message, release='skipped', stale=False, latest=42, newer=None, **changes):
            event = dict(run, **changes)
            jobs = [*jobs, dict(name='desktop', conclusion='success')]
            if release_build:
                jobs.append(dict(name='release', conclusion=release))
            responses = {
                'actions/workflows/99/runs?branch=main&event=push&per_page=1': dict(workflow_runs=[dict(id=latest)]),
                'actions/runs/42/jobs?per_page=100': dict(total_count=len(jobs), jobs=jobs),
                'check-runs/7/annotations': [dict(message=annotation)],
                'check-runs/8/annotations': [dict(message=annotation)],
                'actions/runs/42': dict(event, run_attempt=event['run_attempt'] + int(stale)),
                'actions/runs/42/rerun-failed-jobs': {},
            }

            if newer is not None:
                responses['actions/workflows/release.yml/runs?per_page=100'] = dict(workflow_runs=[
                    dict(id=42, run_number=263, head_branch=event['head_branch']),
                    dict(id=43, run_number=264, head_branch=newer),
                ])

            def gh(command):
                self.assertEqual(command[:2], ['gh', 'api'])
                return json.dumps(responses[command[2].removeprefix('repos/test/nightjar/')])

            with tempfile.TemporaryDirectory() as folder:
                path = pathlib.Path(folder) / 'event.json'
                path.write_text(json.dumps(dict(workflow_run=event)))
                with mock.patch.dict(os.environ, GITHUB_EVENT_PATH=str(path), GITHUB_REPOSITORY='test/nightjar'), \
                     mock.patch.object(subprocess, 'check_output', side_effect=gh) as api, \
                     contextlib.redirect_stdout(io.StringIO()), contextlib.suppress(SystemExit):
                    exec(step['run'], {})
            return [c.args[0][2:] for c in api.call_args_list if 'POST' in c.args[0]]

        retry = [['repos/test/nightjar/actions/runs/42/rerun-failed-jobs', '--method', 'POST']]
        self.assertEqual(replay(mac, ios), retry)
        self.assertEqual(replay(), [])
        self.assertEqual(replay(mac, run_attempt=4), [])
        self.assertEqual(replay(mac, stale=True), [])
        self.assertEqual(replay(mac, annotation='Cancelled by user'), [])
        self.assertEqual(replay(mac, dict(ios, conclusion='failure')), [])
        self.assertEqual(replay(dict(mac, runner_name='Mac')), [])
        self.assertEqual(replay(dict(mac, steps=[{}])), [])
        self.assertEqual(replay(dict(mac, labels=['ubuntu-latest'])), [])
        return replay, mac, retry

    def test_retry_only_unassigned_apple_jobs_before_publication(self):
        replay, mac, retry = self._apple_retry('client/.github/workflows/retry-apple-runner.yml', release_build=True)
        self.assertEqual(replay(mac, event='push', head_branch='v7.9.1', run_attempt=3), retry)
        rc = 'v7.9.3-rc.8'
        self.assertEqual(replay(mac, head_branch=rc, newer='main'), retry)
        self.assertEqual(replay(mac, head_branch=rc, newer='v7.9.3-rc.9'), [])
        self.assertEqual(replay(mac, head_branch=rc, newer='v7.9.3'), [])
        self.assertEqual(replay(mac, head_branch=rc, event='push'), [])
        self.assertEqual(replay(mac, head_branch='v7.9.3-beta.1'), [])
        self.assertEqual(replay(mac, release='success'), [])

    def test_retry_unassigned_apple_jobs_on_latest_main_push(self):
        replay, mac, retry = self._apple_retry('.github/workflows/retry-apple-runner.yml', release_build=False)
        self.assertEqual(replay(dict(mac, name='KosmicKrisp on macos-26'), run_attempt=3), retry)
        self.assertEqual(replay(mac, latest=43), [])

    def test_stable_dry_run_requires_both_apple_packages_even_with_override(self):
        workflow = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        steps = workflow['jobs']['release']['steps']
        audit = next(s['run'] for s in steps if s.get('name') == 'Check the release packages')
        script = audit.split("python3 - <<'PY'\n")[1].split('\nPY\n')[0]

        def check(missing='', version='7.9.3', publish='false', override='false'):
            env = dict(VERSION=version, PUBLISH=publish, ALLOW_INCOMPLETE=override)
            with mock.patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(pathlib.Path, 'is_file', lambda p: not (missing and p.name.endswith(missing))), \
                 mock.patch.object(pathlib.Path, 'stat', return_value=mock.Mock(st_size=1)):
                exec(script, {})

        check()
        for suffix in ('macos-universal.dmg', '.ipa'):
            with self.assertRaises(SystemExit):
                check(suffix, override='true')
            with self.assertRaises(SystemExit):
                check(suffix, publish='true')
            check(suffix, publish='true', override='true')
            check(suffix, version='7.9.3-rc.1', publish='true')

    def test_promoted_releases_reach_the_feeds_and_play_despite_skipped_builds(self):
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        jobs = release['jobs']
        for job in ('play', 'pages-repos'):
            # Implicit success() also checks the skipped build ancestors on a promotion.
            gate = jobs[job]['if']
            self.assertIn('!cancelled()', gate)
            self.assertIn("needs.preflight.result == 'success'", gate)
            self.assertIn("needs.release.result == 'success'", gate)
        self.assertIn("needs.release.outputs.published == 'true'", jobs['pages-repos']['env']['PUBLISH_PAGES'])

    def test_feed_refresh_uses_verified_public_files_and_preserves_dry_run(self):
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        inputs = (release.get('on') or release[True])['workflow_dispatch']['inputs']
        self.assertIs(inputs['refresh_repositories']['default'], False)
        self.assertIs(inputs['dry_run']['default'], True)
        jobs = release['jobs']
        self.assertIn('!inputs.refresh_repositories', jobs['preflight']['if'])
        self.assertIn("needs.preflight.result == 'success'", jobs['release']['if'])
        feeds = jobs['pages-repos']
        self.assertIn("github.ref == 'refs/heads/main'", feeds['if'])
        self.assertIn("needs.release.result == 'skipped'", feeds['if'])
        self.assertIn('!inputs.dry_run', feeds['env']['PUBLISH_PAGES'])
        for step in feeds['steps']:
            if step.get('uses', '').startswith('actions/download-artifact@'):
                self.assertIn('!inputs.refresh_repositories', step['if'])
        fetch = next(s['run'] for s in feeds['steps'] if s.get('if') == 'inputs.refresh_repositories')
        self.assertIn('.isDraft == false and .isPrerelease == false', fetch)
        self.assertIn('test "$expected" = "sha256:$actual"', fetch)
        self.assertIn('grep -Fxq "$actual  $name" "$sums"', fetch)

    def test_mirror_gate_watches_nextest_and_returns_from_function(self):
        mirror = yaml.safe_load((ci.ROOT / '.github/workflows/nightjar-mirror.yml').read_text(encoding='utf-8'))
        gate = next(s['run'] for s in mirror['jobs']['mirror']['steps'] if s.get('id') == 'gate')
        android = gate[gate.index('check nightjar-android.yml'):gate.index('check nightjar-macos.yml')]
        macos = gate[gate.index('check nightjar-macos.yml'):gate.index('check nightjar-ios.yml')]
        self.assertIn('.config/nextest.toml', android)
        self.assertIn('.config/nextest.toml', macos)
        self.assertIn('client/packaging/homebrew', macos)
        body = gate[gate.index('check()'):gate.index('check nightjar-android.yml')]
        self.assertNotIn('exit 0', body)
        self.assertIn('return 1', body)
        loop_body = body[body.index('run="$status $conclusion"'):body.index('done <')]
        self.assertIn('break', loop_body)

    def test_release_homebrew_token_is_masked_via_git_config_and_signing_script_matches(self):
        release_text = (ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8')
        release = yaml.safe_load(release_text)
        pages_steps = release['jobs']['pages-repos']['steps']
        tap_run = next(s['run'] for s in pages_steps if s.get('name') == 'Publish Homebrew Cask to RamazanKara/homebrew-tap')
        self.assertIn('::add-mask::$auth', tap_run)
        self.assertIn('GIT_CONFIG_COUNT=1', tap_run)
        self.assertIn('GIT_CONFIG_KEY_0=', tap_run)
        self.assertIn('GIT_CONFIG_VALUE_0=', tap_run)
        self.assertNotIn('git -c ', tap_run)
        self.assertNotIn(' -c "http.', tap_run)

        sign_ps1 = (ci.ROOT / 'client/scripts/sign-windows-release.ps1').read_text(encoding='utf-8')
        unsigned_marker = 'the desktop, iOS/iPadOS and TV packages (Windows installer and zip; '
        self.assertIn(f"$unsigned = '{unsigned_marker}'", sign_ps1)
        self.assertIn(unsigned_marker, release_text)

    def test_nightjar_windows_payload_signing(self):
        client = ci.ROOT / 'client'
        workflow = (client / '.github/workflows/release.yml').read_text(encoding='utf-8')
        signer = (client / 'scripts/sign-windows-release.ps1').read_text(encoding='utf-8')
        steps = yaml.safe_load(workflow)['jobs']['sign-windows']['steps']
        commands = [step.get('run', '') for step in steps]
        policy = next(i for i, cmd in enumerate(commands) if 'test-windows-release-payload.ps1 -From unsigned' in cmd)
        login = next(i for i, cmd in enumerate(commands) if 'certum-login.ps1' in cmd)
        sign = next(i for i, cmd in enumerate(commands) if 'sign-windows-release.ps1' in cmd)
        self.assertLess(policy, login)
        self.assertLess(login, sign)
        self.assertIn('-From unsigned', commands[sign])
        self.assertIn('-Smoke', commands[sign])
        self.assertLess(signer.index('Expand-ReleasePayload $zip $verify'), signer.index('Assert-Signed $path'))
        self.assertLess(signer.index('Assert-Signed $path'), signer.rindex("build-installer.ps1'"))
        for text in (workflow, signer):
            self.assertIn('the bundled Windows DLLs are also signed', text)

    def test_desktop_media_paths_and_dry_run_signing_environment(self):
        release_text = (ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8')
        agents_text = (ci.ROOT / 'client/AGENTS.md').read_text(encoding='utf-8')
        self.assertNotIn('protocol/desktop/ffmpeg-decode-only.sh', release_text)
        self.assertIn('protocol/desktop-media/ffmpeg-decode-only.sh', release_text)
        self.assertNotIn('protocol/desktop/src/metal/generate.py', agents_text)
        self.assertIn('protocol/desktop-media/src/metal/generate.py', agents_text)
        release = yaml.safe_load(release_text)
        sign_win = release['jobs']['sign-windows']
        self.assertIn("refs/heads/main", sign_win['environment'])
        self.assertIn("refs/tags/v", sign_win['environment'])
        self.assertIn("refs/heads/main", sign_win['env']['SIGN'])

    def test_apple_tv_artifacts_are_verified_in_both_read_only_workflows(self):
        for path, root in (('.github/workflows/nightjar-ios.yml', 'client/protocol'),
                           ('client/.github/workflows/ios.yml', 'protocol')):
            workflow = yaml.safe_load((ci.ROOT / path).read_text(encoding='utf-8'))
            self.assertEqual(workflow['permissions'], {'contents': 'read'})
            jobs = workflow['jobs']
            self.assertTrue({'ios-device', 'ios-simulator', 'tvos'} <= jobs.keys())
            tv = jobs['tvos']
            self.assertNotIn('environment', tv)
            self.assertNotIn('secrets.', str(tv))
            self.assertEqual(tv['defaults']['run']['working-directory'], root)
            self.assertRegex(tv['env']['NIGHTJAR_TVOS_TOOLCHAIN'], r'^nightly-\d{4}-\d{2}-\d{2}$')
            steps = tv['steps']
            self.assertFalse(steps[0]['with']['persist-credentials'])
            upload = next(i for i, step in enumerate(steps) if step.get('uses', '').startswith('actions/upload-artifact@'))
            runs = '\n'.join(step.get('run', '') for step in steps[:upload])
            self.assertIn('--component rust-src', runs)
            self.assertLess(runs.index('package-ios.py --tvos --ipa'), runs.index('verify_ios_bundle.py --platform tvos'))
            self.assertEqual(steps[upload]['with']['path'], f'{root}/target/aarch64-apple-tvos/release/Nightjar-*-tvos-arm64.ipa')
            self.assertEqual(steps[upload]['with']['if-no-files-found'], 'error')
            for step in steps:
                if step.get('uses', '').startswith('actions/cache/'):
                    self.assertIn('ios-native/appletvos-*/prefix', step['with']['path'])
                if step.get('uses', '').startswith('actions/cache/save@'):
                    self.assertIn("github.ref == 'refs/heads/main'", step['if'])

    def test_ios_jobs_use_xcode_27_and_keep_ios_16_deployment_target(self):
        for path in ('.github/workflows/nightjar-ios.yml', 'client/.github/workflows/ios.yml'):
            workflow = yaml.safe_load((ci.ROOT / path).read_text(encoding='utf-8'))
            for name in ('ios-device', 'ios-simulator', 'tvos'):
                job = workflow['jobs'][name]
                self.assertEqual(job['runs-on'], 'xcode-27', f'{path}: {name}')
                if name != 'tvos':
                    self.assertEqual(job['env']['IPHONEOS_DEPLOYMENT_TARGET'], '16.0', f'{path}: {name}')
                    self.assertIn('xcode-27', job['name'], f'{path}: {name}')
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        ios_job = release['jobs']['ios']
        self.assertEqual(ios_job['runs-on'], 'xcode-27')
        self.assertEqual(ios_job['env']['IPHONEOS_DEPLOYMENT_TARGET'], '16.0')

    def test_ios_simulator_steps_use_shared_scripts_and_boot_after_build(self):
        scripts_dir = ci.ROOT / 'client' / 'scripts'
        boot_script = scripts_dir / 'ios-simulator-boot.sh'
        verify_script = scripts_dir / 'ios-simulator-verify.sh'
        bash = shutil.which('bash')
        if os.name == 'nt':
            git_bash = pathlib.Path(os.environ.get('ProgramFiles', r'C:\Program Files')) / 'Git/bin/bash.exe'
            bash = str(git_bash) if git_bash.is_file() else None
        for script in (boot_script, verify_script):
            self.assertTrue(script.is_file(), f'missing {script}')
            if os.name != 'nt':
                self.assertTrue(script.stat().st_mode & 0o111, f'{script} must be executable')
            raw = script.read_bytes()
            self.assertNotIn(b'\r', raw, f'{script} must use LF line endings')
            text = raw.decode('utf-8')
            self.assertTrue(text.startswith('#!/usr/bin/env bash\n'), script)
            self.assertIn('\nset -euo pipefail\n', text, script)
            self.assertNotIn('client/', text, f'{script} must stay mirror-independent')
            if bash:
                res = subprocess.run([bash, '-n', str(script)], capture_output=True, text=True, timeout=15)
                self.assertEqual(res.returncode, 0, f'{script}: {res.stderr}')

        boot_text = boot_script.read_text(encoding='utf-8')
        self.assertIn('echo "SIM_UDID=$udid" >> "$GITHUB_ENV"', boot_text)
        self.assertIn('xcrun simctl boot "$udid" || true', boot_text)
        verify_text = verify_script.read_text(encoding='utf-8')
        self.assertIn('udid="$SIM_UDID"', verify_text)
        self.assertIn('target/$SIM_TRIPLE/debug/Nightjar.app', verify_text)
        self.assertIn('io.github.ramazankara.nightjar.ios', verify_text)
        self.assertIn('$RUNNER_TEMP/ios-artifacts/ios-simulator-launch.png', verify_text)

        for wf_path, workdir in (('.github/workflows/nightjar-ios.yml', 'client/protocol'),
                                 ('client/.github/workflows/ios.yml', 'protocol')):
            workflow = yaml.safe_load((ci.ROOT / wf_path).read_text(encoding='utf-8'))
            sim_job = workflow['jobs']['ios-simulator']
            self.assertEqual(sim_job['defaults']['run']['working-directory'], workdir, wf_path)
            steps = sim_job['steps']
            boot_idx, boot_step = next((i, s) for i, s in enumerate(steps)
                                       if s.get('name') == 'Select and start booting iOS Simulator')
            build_idx = next(i for i, s in enumerate(steps)
                             if s.get('name') == 'Build and verify simulator .app')
            verify_idx, verify_step = next((i, s) for i, s in enumerate(steps)
                                           if s.get('name') == 'Smoke-test Nightjar.app on a booted iOS Simulator')
            # Boot after compiling so iOS 27 Simulator does not starve rustc on 3-core/7 GB runners.
            self.assertLess(build_idx, boot_idx, wf_path)
            self.assertLess(boot_idx, verify_idx, wf_path)
            self.assertEqual(boot_step['run'].strip(), 'bash ../scripts/ios-simulator-boot.sh', wf_path)
            self.assertEqual(verify_step['run'].strip(), 'bash ../scripts/ios-simulator-verify.sh', wf_path)
            resolved = ((ci.ROOT / wf_path).parents[2] if wf_path.startswith('client/') else ci.ROOT) / workdir
            self.assertEqual((resolved / '../scripts/ios-simulator-boot.sh').resolve(), boot_script.resolve(), wf_path)
            self.assertEqual((resolved / '../scripts/ios-simulator-verify.sh').resolve(), verify_script.resolve(), wf_path)

    def test_windows_dependency_caches_and_validation_only_codegen(self):
        jobs = yaml.safe_load((ci.ROOT / '.github/workflows/rust-windows.yml').read_text(encoding='utf-8'))['jobs']
        for name in ('test', 'lint', 'windows'):
            steps = jobs[name]['steps']
            for cache in (('sdk-cache', 'iddcx-cache') if name == 'windows' else ('sdk-cache',)):
                restore = next(s for s in steps if s.get('id') == cache)
                save = next(s for s in steps if f'steps.{cache}.outputs.cache-primary-key' in s.get('with', {}).get('key', ''))
                self.assertEqual(save['with']['path'], restore['with']['path'], name)
                self.assertIn("github.ref == 'refs/heads/main'", save['if'])
                if name == 'windows':
                    for step in (restore, save):
                        self.assertIn("SIGNPATH_ENABLED != 'true'", step['if'])
                if cache == 'sdk-cache':
                    self.assertEqual(restore['with']['path'].splitlines(), [
                        f'~/AppData/Local/ButterpolloRust/sdk/{prefix}' for prefix in ('pyrowave-a32b05e0', 'ffmpeg-8.1.3')
                    ])
        steps = jobs['windows']['steps']
        rust = next(s['with'] for s in steps if s.get('uses', '').startswith('Swatinem/rust-cache@'))
        for driver in ('vdisplay', 'vgamepad'):
            self.assertIn(f'rust/drivers/rubylight-{driver} -> target', rust['workspaces'])
        self.assertIn('fetch-iddcx.ps1', rust['key'])
        self.assertNotIn('rust/service', rust['workspaces'])
        package = next(s for s in steps if s.get('name') == 'Build and package Rust')
        self.assertIn("-ValidationBuild:($env:VALIDATION_ONLY -eq 'true')", package['run'])
        self.assertEqual(package['env']['VALIDATION_ONLY'],
                         "${{ github.event_name == 'pull_request' || startsWith(github.ref, 'refs/heads/wip/') || "
                         "(github.event_name == 'workflow_dispatch' && !inputs.publish && github.ref_type != 'tag') }}")
        self.assertNotIn('CARGO_PROFILE_RELEASE_CODEGEN_UNITS', jobs['windows']['env'])

    def test_macos_universal_runs_in_parallel_and_uses_distinct_media_caches(self):
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        release_caches = [s['with'] for s in release['jobs']['desktop-macos']['steps']
                          if s.get('with', {}).get('key', '').startswith('macos-media-')]
        for path in ('.github/workflows/nightjar-macos.yml', 'client/.github/workflows/macos.yml'):
            jobs = yaml.safe_load((ci.ROOT / path).read_text(encoding='utf-8'))['jobs']
            universal = jobs['universal']
            self.assertNotIn('needs', universal)
            self.assertEqual(universal['env']['MEDIA_ARCH'], 'x86_64')
            desktop = '\n'.join(s.get('run', '') for s in jobs['desktop']['steps'])
            self.assertIn('package-macos.py --debug\n', desktop)
            self.assertNotIn('--pyrowave-metal', desktop)
            runs = '\n'.join(s.get('run', '') for s in universal['steps'])
            for check in ('--debug --pyrowave-metal', 'pyrowave_mode::tests', '--arch x86_64 --zip',
                          'package-macos-universal.py', '--arch universal --pyrowave-metal'):
                self.assertIn(check, runs, path)
            for cache_id, variant in (('metal-cache', 'arm64-metal'), ('media-cache', 'x86_64-regular')):
                restore = next(s['with'] for s in universal['steps'] if s.get('id') == cache_id)
                cache = {k: v.replace('${{ env.MEDIA_ARCH }}', universal['env']['MEDIA_ARCH']).replace('client/', '')
                         for k, v in restore.items()}
                self.assertIn(variant, cache['key'])
                self.assertIn('metal-command-queue.patch', cache['key'])
                for metal_input in ('metal-gpu-textures.patch', 'pyrowave-sdk.pin'):
                    self.assertEqual(metal_input in cache['key'], cache_id == 'metal-cache')
                self.assertIn(cache, release_caches)

    def test_nightjar_validation_profiles_leave_shipping_codegen_alone(self):
        mac = yaml.safe_load((ci.ROOT / '.github/workflows/nightjar-macos.yml').read_text(encoding='utf-8'))
        self.assertEqual(mac['jobs']['kosmickrisp']['env']['CARGO_PROFILE_RELEASE_CODEGEN_UNITS'], '16')
        for path in ('.github/workflows/nightjar-ios.yml', 'client/.github/workflows/ios.yml'):
            jobs = yaml.safe_load((ci.ROOT / path).read_text(encoding='utf-8'))['jobs']
            for name in ('ios-device', 'tvos'):
                self.assertEqual(jobs[name]['env']['CARGO_PROFILE_RELEASE_CODEGEN_UNITS'], '16', path)
        release = (ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8')
        self.assertNotIn('CARGO_PROFILE_RELEASE_CODEGEN_UNITS', release)
        self.assertNotIn('android-ci', release)
        profiles = tomllib.loads((ci.ROOT / 'client/protocol/Cargo.toml').read_text(encoding='utf-8'))['profile']
        self.assertEqual(profiles['dev']['package']['rav1d']['opt-level'], 3)
        self.assertEqual(profiles['android-ci']['codegen-units'], 16)
        self.assertEqual(profiles['release']['codegen-units'], 1)

    def test_release_workflow_builds_verifies_and_publishes_ios_ipa(self):
        release_text = (ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8')
        release = yaml.safe_load(release_text)
        ios_job = release['jobs']['ios']
        self.assertEqual(ios_job['needs'], 'preflight')
        self.assertTrue(ios_job['continue-on-error'])
        ios_runs = '\n'.join(s.get('run', '') for s in ios_job['steps'])
        self.assertIn('package-ios.py --ipa', ios_runs)
        self.assertIn('verify_ios_bundle.py --platform device --arch arm64', ios_runs)
        self.assertIn('nightjar-ios-${VERSION}-arm64.ipa', ios_runs)
        release_job = release['jobs']['release']
        self.assertIn('ios', release_job['needs'])
        publish_run = next(s['run'] for s in release_job['steps'] if s.get('id') == 'publish')
        self.assertIn('ios/nightjar-ios-${VERSION}-arm64.ipa', publish_run)
        generate = next(s for s in release_job['steps'] if 'gen_ios_source.py' in s.get('run', ''))
        self.assertIn("!contains(env.VERSION, '-')", generate['if'])
        self.assertIn('--ipa "$ipa"', generate['run'])
        self.assertIn('--out nightjar-source.json', generate['run'])
        self.assertIn('cp nightjar-source.json out/', publish_run)
        self.assertIn('sha256sum nightjar-*', publish_run)

    def test_optional_webos44_package_survives_promotion_without_replacing_the_tv_feed(self):
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        jobs = release['jobs']
        self.assertTrue(jobs['webos44']['continue-on-error'])
        self.assertIn('webos44', jobs['release']['needs'])
        self.assertNotIn('needs.webos44.result', jobs['release']['if'])
        steps = jobs['release']['steps']
        fetch = next(s for s in steps if s.get('with', {}).get('name') == 'webos44-release')
        self.assertIn("needs.webos44.outputs.package_id != ''", fetch['if'])
        self.assertEqual(fetch['with']['path'], 'webos44')
        preflight = '\n'.join(s.get('run', '') for s in jobs['preflight']['steps'])
        self.assertIn('"webos44-release"', preflight.split('optional_files = {', 1)[1].split('all_known_files =', 1)[0])
        runs = '\n'.join(s.get('run', '') for s in steps)
        self.assertIn('"webos44-release": ["webos44"]', runs)
        self.assertIn('("webos44-release", "webos44", [', runs)
        self.assertIn('cp webos44-meta/manifest.json out/com.butterpollo.nightjar.manifest.json', runs)
        self.assertIn('nightjar.flatpakref com.butterpollo.nightjar*', runs)
        self.assertNotIn('webos44', str(jobs['pages-repos']))

    def test_rc_workflow_deletes_draft_and_tag_on_dispatch_failure_and_keeps_scripts_synced(self):
        rc_wf = yaml.safe_load((ci.ROOT / 'client/.github/workflows/rc.yml').read_text(encoding='utf-8'))
        last_step = rc_wf['jobs']['rc']['steps'][-1]['run']
        self.assertIn('gh release create', last_step)
        self.assertIn('gh workflow run release.yml', last_step)
        self.assertLess(last_step.index('gh workflow run release.yml'), last_step.rindex('refs/tags/$TAG'))
        self.assertEqual(
            (ci.ROOT / '.github/scripts/rc.mjs').read_bytes(),
            (ci.ROOT / 'client/.github/scripts/rc.mjs').read_bytes(),
        )


def _git(cwd, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@t',
               GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@t',
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
    out = subprocess.run(['git', '-C', str(cwd), *args], env=env, capture_output=True, text=True)
    if out.returncode:
        raise AssertionError(f'git {args}: {out.stderr}')
    return out.stdout.strip()


class NightjarAutomationScripts(unittest.TestCase):
    def test_issue_version_check_respects_device_reports_and_maintainer_labels(self):
        # Both release trackers run this script standalone. Stub all reads and
        # let the built-in dry run report any attempted writes.
        with tempfile.TemporaryDirectory() as td:
            event = pathlib.Path(td) / 'event.json'
            mock_api = pathlib.Path(td) / 'api.cjs'
            mock_api.write_text("""
                globalThis.fetch = async (url) => {
                    if (url.endsWith('/releases/latest')) {
                        return {ok: true, json: () => ({tag_name: 'v8.0.1', html_url: 'release'})};
                    }
                    const page = Number(new URL(url).searchParams.get('page') ?? 1);
                    const comments = JSON.parse(process.env.FAKE_PAGES)[page - 1] ?? [];
                    return {ok: true, json: () => comments};
                };
            """, encoding='utf-8')
            def run(labels, version, pages=()):
                issue = {'number': 360, 'state': 'open', 'labels': [{'name': n} for n in ['bug', *labels]],
                         'body': '### App version\n\n' + version}
                event.write_text(json.dumps({'issue': issue}), encoding='utf-8')
                env = dict(os.environ, GITHUB_REPOSITORY='o/r', GITHUB_EVENT_PATH=str(event), DRY_RUN='1',
                           APP_NAME='App', APP_HEADING='App version', HOST_REPO='', FAKE_PAGES=json.dumps(pages))
                script = ci.ROOT / 'client/.github/scripts/issue-version-check.mjs'
                return subprocess.check_output(['node', '--require', str(mock_api), str(script)],
                                               env=env, text=True, timeout=10)

            first = run([], 'latest')
            self.assertIn('<!-- labels: needs info -->', first)
            self.assertIn('POST /repos/o/r/issues/360/labels', first)
            self.assertEqual(run(['device-results'], ''), '')
            human = run(['needs info'], 'latest')
            self.assertIn('has no version number', human)
            self.assertNotIn('<!-- labels: needs info -->', human)
            marker = '<!-- issue-version-check --><!-- labels: outdated version -->'
            user = {'user': {'login': 'reporter'}, 'body': marker, 'id': 42}
            bot = {'user': {'login': 'github-actions[bot]'}, 'body': marker, 'id': 101}
            fixed = run(['outdated version', 'needs info'], '8.0.1', [[user] * 100, [bot]])
            self.assertIn('DELETE /repos/o/r/issues/comments/101', fixed)
            self.assertIn('DELETE /repos/o/r/issues/360/labels/outdated%20version', fixed)
            self.assertNotIn('comments/42', fixed)
            self.assertNotIn('labels/needs%20info', fixed)
            self.assertEqual((ci.ROOT / '.github/scripts/issue-version-check.mjs').read_bytes(),
                             (ci.ROOT / 'client/.github/scripts/issue-version-check.mjs').read_bytes())

    def test_rc_prune_removes_superseded_failed_draft_and_keeps_full_release(self):
        requests = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append(('GET', self.path))
                if self.path.startswith('/repos/o/r/releases'):
                    data = [
                        {'id': 1, 'tag_name': 'v6.4.1', 'draft': False, 'prerelease': False, 'created_at': '2026-11-01T00:00:00Z'},
                        {'id': 2, 'tag_name': 'v6.4.2-rc.10', 'draft': False, 'prerelease': True, 'created_at': '2026-11-10T00:00:00Z'},
                        # Failed draft created after rc.10 whose version key sorts below rc.10.
                        {'id': 3, 'tag_name': 'v6.4.2-rc.9', 'draft': True, 'prerelease': True, 'created_at': '2026-11-11T00:00:00Z'},
                    ]
                    raw = json.dumps(data).encode()
                    self.send_response(200)
                    self.send_header('Content-Type', 'application/json')
                    self.send_header('Content-Length', str(len(raw)))
                    self.end_headers()
                    self.wfile.write(raw)
                    return
                self.send_response(404)
                self.end_headers()

            def do_DELETE(self):
                requests.append(('DELETE', self.path))
                self.send_response(204)
                self.end_headers()

            def log_message(self, *_args):
                pass

        srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        threading.Thread(target=srv.serve_forever, kwargs={'poll_interval': 0.01}, daemon=True).start()
        env = dict(os.environ, GITHUB_API_URL=f'http://127.0.0.1:{srv.server_address[1]}',
                   GITHUB_REPOSITORY='o/r', GITHUB_TOKEN='tok')
        res = subprocess.run(['node', str(ci.ROOT / 'client/.github/scripts/rc.mjs'), 'prune'],
                             capture_output=True, text=True, env=env, timeout=20)
        self.assertEqual(res.returncode, 0, res.stderr)
        deletes = [p for m, p in requests if m == 'DELETE']
        self.assertEqual(deletes, ['/repos/o/r/releases/3', '/repos/o/r/git/refs/tags/v6.4.2-rc.9'])

    def test_device_results_writes_data_branch_never_main_and_comments_on_failure(self):
        comments = []
        patches = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def _json(self, code, payload=None):
                raw = b'' if payload is None else json.dumps(payload).encode()
                self.send_response(code)
                if payload is not None:
                    self.send_header('Content-Type', 'application/json')
                    self.send_header('Content-Length', str(len(raw)))
                self.end_headers()
                if payload is not None:
                    self.wfile.write(raw)

            def do_GET(self):
                if '/comments' in self.path:
                    return self._json(200, comments)
                self._json(404, {})

            def do_POST(self):
                length = int(self.headers.get('Content-Length', '0'))
                body = json.loads(self.rfile.read(length))
                if self.path.endswith('/comments'):
                    entry = {'id': len(comments) + 1, 'user': {'login': 'github-actions[bot]'}, 'body': body['body']}
                    comments.append(entry)
                    return self._json(201, entry)
                self._json(404, {})

            def do_PATCH(self):
                length = int(self.headers.get('Content-Length', '0'))
                body = json.loads(self.rfile.read(length))
                patches.append((self.path, body))
                self._json(200, {})

            def log_message(self, *_args):
                pass

        srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        threading.Thread(target=srv.serve_forever, kwargs={'poll_interval': 0.01}, daemon=True).start()

        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            origin = root / 'origin.git'
            origin.mkdir()
            _git(origin, 'init', '-q', '--bare', '-b', 'main')
            seed = root / 'seed'
            seed.mkdir()
            _git(seed, 'init', '-q', '-b', 'main')
            (seed / 'site/data').mkdir(parents=True)
            (seed / 'docs').mkdir(parents=True)
            shutil.copyfile(ci.ROOT / 'client/site/data/device-results.json', seed / 'site/data/device-results.json')
            shutil.copyfile(ci.ROOT / 'client/docs/devices.md', seed / 'docs/devices.md')
            _git(seed, 'add', '-A')
            _git(seed, 'commit', '-q', '-m', 'seed main')
            _git(seed, 'remote', 'add', 'origin', str(origin))
            _git(seed, 'push', '-q', 'origin', 'main')
            main_before = _git(origin, 'rev-parse', 'refs/heads/main')

            pages = root / 'pages'
            pages.mkdir()
            _git(pages, 'init', '-q', '-b', 'gh-pages')
            (pages / 'index.html').write_text('ok\n', encoding='utf-8')
            _git(pages, 'add', '-A')
            _git(pages, 'commit', '-q', '-m', 'seed pages')
            _git(pages, 'remote', 'add', 'origin', str(origin))
            _git(pages, 'push', '-q', 'origin', 'gh-pages')

            work = root / 'work'
            _git(root, 'clone', '-q', str(origin), 'work')

            sample = json.loads((ci.ROOT / 'client/site/data/device-results.json').read_text(encoding='utf-8'))['entries'][0]['results']
            fresh_results = json.loads(json.dumps(sample))
            fresh_results['model'] = 'Pixel Test Device'
            fresh_results['host'] = 'Synthetic Host'
            fresh_results['decoderBenchmark']['results'][0]['decoder'] = 'c2.test.synth.dec'
            issue_body = '\n'.join([
                '### Device', 'Pixel Test Device',
                '### Results text', '```json', json.dumps(fresh_results), '```',
                '### Stream on this device (optional)', '_No response_',
                '### Publishing', '- [x] OK',
            ])
            event = root / 'event.json'
            event.write_text(json.dumps({
                'issue': {'number': 99, 'state': 'open', 'labels': [{'name': 'device-results'}], 'body': issue_body}
            }), encoding='utf-8')

            env = dict(os.environ,
                       GITHUB_API_URL=f'http://127.0.0.1:{srv.server_address[1]}',
                       GITHUB_SERVER_URL='https://github.com',
                       GITHUB_REPOSITORY='o/r', GITHUB_RUN_ID='777', GITHUB_TOKEN='tok',
                       RUNNER_TEMP=str(root / 'rtmp'))
            (root / 'rtmp').mkdir()
            script = str(ci.ROOT / 'client/.github/scripts/device-results-issue.mjs')
            ok = subprocess.run(['node', script, '--event', str(event), '--today', '2026-11-25'],
                                cwd=str(work), env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
            # main stayed untouched while device-results branch & gh-pages were updated.
            self.assertEqual(_git(origin, 'rev-parse', 'refs/heads/main'), main_before)
            data_tip = _git(origin, 'rev-parse', 'refs/heads/device-results')
            self.assertNotEqual(data_tip, main_before)
            self.assertIn('Pixel Test Device', _git(origin, 'show', f'{data_tip}:site/data/device-results.json'))
            self.assertIn('Pixel Test Device', _git(origin, 'show', 'gh-pages:data/device-results.json'))
            self.assertEqual(len(comments), 1)
            self.assertIn('<!-- device-results-bot -->', comments[0]['body'])
            self.assertTrue(any(p[0].endswith('/issues/99') and p[1]['state'] == 'closed' for p in patches))

            # Now test unexpected push/pages failure posts an explanatory failure comment.
            _git(origin, 'branch', '-D', 'gh-pages')
            fail_results = json.loads(json.dumps(fresh_results))
            fail_results['model'] = 'Pixel Fail Case'
            fail_results['decoderBenchmark']['results'][0]['medianDecodeMs'] = 3.7
            fail_body = '\n'.join([
                '### Device', 'Pixel Fail Case',
                '### Results text', '```json', json.dumps(fail_results), '```',
                '### Stream on this device (optional)', '_No response_',
                '### Publishing', '- [x] OK',
            ])
            event2 = root / 'event2.json'
            event2.write_text(json.dumps({
                'issue': {'number': 100, 'state': 'open', 'labels': [{'name': 'device-results'}],
                          'body': fail_body}
            }), encoding='utf-8')
            comments.clear()
            fail = subprocess.run(['node', script, '--event', str(event2), '--today', '2026-11-25'],
                                  cwd=str(work), env=env, capture_output=True, text=True, timeout=30)
            self.assertNotEqual(fail.returncode, 0)
            self.assertEqual(len(comments), 1)
            self.assertIn('<!-- device-results-bot -->', comments[0]['body'])
            self.assertIn('/actions/runs/777', comments[0]['body'])

    def test_release_extracts_full_release_notes_with_play_fallback(self):
        release = yaml.safe_load((ci.ROOT / 'client/.github/workflows/release.yml').read_text(encoding='utf-8'))
        steps = release['jobs']['release']['steps']
        checkout = next(s for s in steps if s.get('name') == 'Check out release scripts and changelog')
        self.assertFalse(checkout['with'].get('sparse-checkout-cone-mode', True))
        sparse = checkout['with']['sparse-checkout']
        self.assertIn('RELEASE_NOTES.md', sparse)
        self.assertIn('scripts/extract_release_notes.py', sparse)
        self.assertIn('fastlane/metadata/android/en-US/changelogs', sparse)
        publish = next(s['run'] for s in steps if s.get('id') == 'publish')
        self.assertIn('python3 scripts/extract_release_notes.py', publish)
        self.assertIn('--version "$VERSION"', publish)
        self.assertIn('--version-code "$VERSION_CODE"', publish)
        self.assertIn('--signing-note "$SIGNING_NOTE"', publish)
        self.assertIn('--out release-notes.md', publish)
        self.assertTrue((ci.ROOT / 'client/scripts/extract_release_notes.py').is_file())


if __name__ == '__main__':
    unittest.main()
