# ralphlike

파이프라인 기반 Claude Code 하네스. 7단계(요구사항 → 명세 → 계획 → 테스트 → 구현 → 검증 → 리뷰)를 순차 강제하며, 각 단계의 종료 조건을 LLM 외부 게이트(아티팩트 + bash 스크립트)로 검증한다. ralph 루프의 자율성에 결정론적 게이트를 결합한 구조.

## 빌드 / 설치

```bash
# 빌드만 (target/release/evo에 산출 — 명령어 이름은 evo)
cargo build --release

# PATH에 설치 (~/.cargo/bin이 PATH에 없으면 --root로 위치 지정)
cargo install --path .
cargo install --path . --root ~/.local       # ~/.local/bin/evo
```

요구사항: Rust 1.94+, `claude` CLI (Pro/Max 구독 또는 API key), `git`, `bash`.

## 빠른 시작

```bash
# 1. 작업할 빈 git repo 준비 (worktree 격리에 필요)
mkdir my-feature && cd my-feature && git init && git commit --allow-empty -m init

# 2. 실행 (셋 중 아무거나)
evo run "Build a Python CLI that converts CSV to JSON"   # positional
echo "Build a CLI..." | evo run                          # stdin
evo run -f req.md                                        # file (multi-line)
```

실행 결과는 `runs/<uuid>/workspace/`에 git worktree로 격리된다 (성공 시 보존, 실패 시 자동 삭제).

## 명령어

```bash
evo show                                 # 파이프라인 + stage 설정 출력
evo run "<requirement text>"             # positional 텍스트
echo "<requirement>" | evo run           # 파이프 stdin
evo run -f req.md                        # 파일 (긴 multi-line)
evo resume <run_id>                      # 중단된 실행 재개
```

요구사항 입력 우선순위: `-f` 파일 > positional > stdin.

`--pipeline <path>` 기본값 `pipeline.yaml`, `--repo <path>` 기본값 `.`.

## 산출물 구조

```
runs/<uuid>/
├── workspace/          # git worktree (실제 작업 공간)
│   ├── CLAUDE.md       # ← 누적 실패 lessons (자동 갱신, 마커 블록)
│   └── artifacts/      # 각 stage 산출물
│       ├── requirement.md
│       ├── spec.md
│       ├── plan.md
│       ├── test_plan.md
│       ├── implement_log.md
│       ├── verify_report.md
│       └── review.md
├── feedback/           # ← stage별 실패 ledger (jsonl)
│   ├── plan.jsonl
│   ├── test.jsonl
│   └── ...
├── state.json          # 진행 상태 (재개 가능)
└── trace.jsonl         # 모든 이벤트 로그
```

## 7-stage 파이프라인

| Stage | 모델 | Gate가 검증 |
|-------|------|------------|
| requirement | opus | US/AC 구조 |
| spec | opus | 모든 AC가 spec에 매핑 |
| plan | opus | 모든 AC가 task에 매핑 |
| test | sonnet | RED 확인 + AC 커버리지 |
| implement | sonnet | **실제 테스트 명령 실행 → 0 실패** |
| verify | haiku | Build/Test/Lint/Type Check 모두 PASS \| SKIP |
| review | opus | Verdict ≠ REQUEST_CHANGES + 모든 AC audited |

기본 정책: 3회 재시도 → 실패 시 이전 stage 회귀 (review만 인간 에스컬레이션).

## 커스터마이징

### Stage 수정
`stages/<id>/` 안의 4개 파일을 편집:
- `stage.yaml` — 모델/재시도/도구 권한/필수 아티팩트
- `system_prompt.md` — stage별 시스템 프롬프트
- `user_prompt.md` — 매 호출 user 메시지
- `gate.sh` — 종료 조건 검증 (exit 0 = 통과)

### Stage 추가
1. `stages/<new-id>/` 디렉토리 생성, 위 4개 파일 작성
2. `pipeline.yaml`의 `stages:` 리스트에 ID 추가

### 파이프라인 변경
`pipeline.yaml`의 `stages:` 순서를 바꾸거나 일부만 활성화. defaults에서 전역 모델/재시도/정책 조정.

## 진행 상황 보기

실행 중 stderr로 LLM 이벤트가 라이브 스트리밍된다. claude `--output-format stream-json`을 파싱해 Claude Code 인터랙티브 출력과 동일한 시각 형식(`⏺` 도구·메시지, `⎿` 결과)으로 렌더링하며, stage 전환은 헤더로 구분한다:

```
─── spec (opus) ───

✻ Thinking…
  Mapping AC1 to a testable behavior...
⏺ Read(artifacts/requirement.md)
  ⎿  # Requirement ...
     ...
⏺ AC1은 다음과 같이 명세됩니다...

✓ ok · 3 turn(s) · 12.4s · $0.0421
```

stdout은 깨끗하게 두므로 `evo run ... > log.txt` 로 리다이렉트해도 진행 출력은 터미널에 남는다.

## 피드백 루프

게이트가 실패하면 같은 모델이 같은 프롬프트로 무한히 같은 실수를 반복할 수 있다. 이를 막기 위해 모든 게이트 실패는 **두 경로**로 다음 시도에 전달된다:

### 1. Stage-내 retry context (user prompt 부착)
같은 stage가 재시도될 때, `runs/<id>/feedback/<stage>.jsonl`에서 최근 5건의 실패 사유를 읽어 user prompt 끝에 붙여 보낸다:

```
[Retry context — prior gate failures in this stage, oldest first]
- attempt 1: missing required artifacts: tests/
- attempt 2: tests/ has no files
- attempt 3: AC(s) not covered: AC-14

Address each before producing output. Do not repeat the same mistake.
```

ledger는 **롤백·성공 무관하게 누적**된다. test가 plan으로 롤백된 뒤 plan이 다시 진행해 test로 내려와도, 이전 test 시도들의 실패 사유가 그대로 보인다.

### 2. Workspace CLAUDE.md (모든 stage 공유)
실패가 발생할 때마다 `workspace/CLAUDE.md`의 마커 블록을 ledger 전체에서 재구성한다:

```markdown
<!-- BEGIN ralphlike-lessons -->
## Lessons learned (auto-recorded by ralphlike)

These are gate failures from prior attempts in this run. Do not repeat them.

### plan
- attempt 1: no tasks found (expected '1. T1: ...' lines)

### test
- attempt 3: AC(s) not covered: AC-14
<!-- END ralphlike-lessons -->
```

claude는 working dir의 CLAUDE.md를 매 호출마다 자동으로 읽으므로, **다음 stage**도 이전 stage들이 어디서 막혔는지 자동으로 본다 — 별도 프롬프트 결선 없이. 마커 외 내용(스타터/사용자 작성분)은 보존된다.

### 3. 진단 정보 자동 부착
실패 사유에 등장하는 경로 토큰(`tests/`, `test_plan.md` 등)을 추출해 워크스페이스에서 stat을 떠 ledger 항목에 같이 붙인다. 가장 흔한 함정은 게이트 메시지가 **실제와 다른 경우** — 이를테면 게이트가 `find tests -type f`로 검사하는데 `tests`가 심볼릭 링크라 파일을 못 찾을 때:

```
### test
- attempt 2: tests/ has no files
  └ tests: symlink → src/test/kotlin/chess (11 file(s) inside)
```

모델이 게이트와 현실의 불일치를 직접 보고 우회 방법(예: 심링크 대신 실제 파일을 `tests/`에 두기)을 찾을 수 있다.

### 4. 동일 실패 반복 시 즉시 에스컬레이션
같은 시그니처(숫자·공백·대소문자 정규화 후)가 **2회 연속** 발생하면 retry/rollback을 건너뛰고 즉시 멈춘다:

```
[ESCALATED] stage 'test' failed 2 attempts in a row with the same signature —
likely a gate misdiagnosis or environmental issue, not a model error.
Inspect runs/<id>/feedback/test.jsonl and resume after fixing.
```

게이트가 거짓 진단을 내거나 환경 문제로 모델이 학습할 수 없는 상황을 빠르게 감지 — 무한 루프와 토큰 낭비를 막는다. 사용자가 게이트나 워크스페이스를 고친 뒤 `evo resume <id>`로 이어 진행.

### 작동 흐름 요약

```
gate 실패
  ├─ trace.jsonl에 stage_failed 이벤트
  ├─ feedback/<stage>.jsonl에 한 줄 append (path 진단 포함)
  ├─ workspace/CLAUDE.md의 마커 블록 재구성
  └─ 직전 K개 시그니처 동일 → 즉시 escalate (정책 무시)

다음 attempt
  ├─ user_prompt 끝에 [Retry context …] 부착   ← stage-내
  └─ claude가 CLAUDE.md를 자동 로드           ← stage-간
```

## 디버깅

```bash
# 실행 추적 (구조화 이벤트만, LLM 본문은 위 stderr 스트림 참고)
tail -f runs/<uuid>/trace.jsonl | jq

# 현재 상태
cat runs/<uuid>/state.json | jq

# stage 산출물 직접 확인
ls runs/<uuid>/workspace/artifacts/

# 누적된 실패 사유 (피드백 루프 입력)
cat runs/<uuid>/feedback/<stage>.jsonl | jq
cat runs/<uuid>/workspace/CLAUDE.md
```

실패한 실행을 디버그하려면 worktree(`runs/<uuid>/workspace/`)가 보존된 상태로 남는다 — 직접 들어가서 게이트 스크립트를 수동 실행해 무엇이 막혔는지 확인 가능.

## 디자인 원칙

1. **게이트는 LLM 외부**: 종료 조건을 bash + 파일 시스템으로 결정. LLM의 "끝났어요" 자기보고를 신뢰하지 않음.
2. **Stage = 데이터**: 코드 변경 없이 마크다운/yaml/bash로 파이프라인 확장.
3. **격리**: 모든 실행이 자체 git worktree. 실험과 폐기가 자유롭다.
4. **재개 가능**: state.json + trace.jsonl로 중단 지점부터 이어서.
5. **실수는 누적 학습**: 게이트 실패는 ledger + workspace CLAUDE.md로 영속화되어 다음 attempt·다음 stage가 같은 함정을 반복하지 않는다.
