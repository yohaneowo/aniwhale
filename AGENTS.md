# AniWhale development in t3code and Orca

`yohaneowo/aniwhale` is a public Rust + Tauri desktop app with a web frontend.
Use only free GitHub-hosted runners for CI. Never connect MSI or any self-hosted runner.
For tasks over three steps, keep progress and next steps in the ignored root `TASKS.md`.
Never put `/target/` in `.worktreeinclude`.

## Quick checks from the repository root (PowerShell)

On Windows use `git clone -c core.autocrlf=false` to keep SQL fixtures in LF and follow `rust-toolchain.toml`.
When several agents share the machine, coordinate one cold Rust build at a time. Reuse the existing
target directory within each checkout. Run the affected test first and share its result with reviewers
working on the same revision. Under memory pressure use `-j 2` for Cargo and `--maxWorkers=1` for Vitest.
The installer script queues overlapping builds in one Windows session. Other Cargo commands do not join that queue.

For a quick first pass on Tauri configuration, command guards, NSIS or release workflow changes,
run `cargo test --locked -p desktop-checks`. It runs the app's `config_tests` and `installer_tests`
without building Tauri. Keep the full desktop checks for app behavior and embedded resources.

Stage new Rust files first. Set `$crate` to each affected crate (`anime-core`, `anime-bt`, `aniwhale-mpv` with `--all-features`, or `anime-desktop`).

```powershell
git fetch origin main
$files = git -c core.quotepath=false diff --name-only --diff-filter=ACMR (git merge-base origin/main HEAD) -- '*.rs'
foreach ($file in $files) {
  $edition = if ($file -like 'third_party/librqbit-*/*') { 2024 } else { 2021 }
  rustfmt --edition $edition --config skip_children=true --check -- $file
  if ($LASTEXITCODE) { throw "rustfmt failed for $file" }
}
$crate = 'anime-core'
cargo clippy -p $crate --locked --all-targets
$argsForTests = if ($crate -eq 'anime-bt') { '--test-threads=1' } # timed upload_cap loopback tests
cargo test -p $crate --locked -- $argsForTests
```

For `web/` use Node 24 and pnpm 10. Run `pnpm -C web install --frozen-lockfile` on setup or lock changes.
Run `pnpm -C web typecheck` and `pnpm -C web test <test-file>` with the affected test path.
Use `pnpm -C web build` for build changes. Leave full cross-platform checks and release packaging to cloud CI.

## Waiting for local checks

Run short commands in the foreground. For a long build or test, keep the tool's job handle,
work on independent tasks, then use its completion notification or bounded wait and check
the exit status. A log line can appear before a command fails, and a missing marker can
leave a sleep loop running after the process has exited.

For a local check in a persistent PowerShell session, start the process through .NET so
the handle and exit code stay available even if it finishes before the first wait.

```powershell
$log = [System.IO.Path]::GetTempFileName()
$start = [System.Diagnostics.ProcessStartInfo]::new('cmd.exe', '/d /c cargo test --locked -p anime-core > "%CHECK_LOG%" 2>&1')
$start.EnvironmentVariables['CHECK_LOG'] = $log
Write-Output "Check log: $log"
$start.WorkingDirectory = $PWD.Path  # repository root
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$process = [System.Diagnostics.Process]::Start($start)

# After independent work, run just this block again if the wait times out.
if ($process.WaitForExit(60000)) {
    $code = $process.ExitCode
    $process.Dispose()
    if ($code -ne 0) { throw "Check failed with exit code $code. See $log" }
} else {
    Write-Warning "Still running (PID $($process.Id)). Keep the handle and $log for the next wait."
}
```

A timeout leaves the process running. Resume waiting on that job before starting another
build. For a service that stays running, use a readiness check with a deadline instead.

## Pull requests and local AI review (babysit-pr)

Use `74855079+yohaneowo@users.noreply.github.com` for author and committer on every commit,
rebase and cherry-pick. Verify with `git log --format='%ae %ce' origin/main..HEAD`. Never merge into main yourself.
Pick one PR label from another vendor family (`review:opus`, `review:neon`, `review:astra` or `review:hydrogen`).
Run locally after labeling and after each push, replacing `<number>` with the PR number.

```powershell
bun run "$env:USERPROFILE\Documents\ai-pr-reviewer\src\cli.ts" --repo yohaneowo/aniwhale --pr <number>
```

Check the review comment and `AI PR Review` on each SHA. Fix, retest and push until green with zero blockers. No round limit.
Stop and report immediately on a second consecutive rejection without progress on the same issue,
a product decision or a review system error.
Never poll in a large context. Once only CI remains, confirm it started, report the PR URL and status, then exit for the coordinator's `watch-pr`.
