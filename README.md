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
│   └── artifacts/      # 각 stage 산출물
│       ├── requirement.md
│       ├── spec.md
│       ├── plan.md
│       ├── test_plan.md
│       ├── implement_log.md
│       ├── verify_report.md
│       └── review.md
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

## 디버깅

```bash
# 실행 추적 (구조화 이벤트만, LLM 본문은 위 stderr 스트림 참고)
tail -f runs/<uuid>/trace.jsonl | jq

# 현재 상태
cat runs/<uuid>/state.json | jq

# stage 산출물 직접 확인
ls runs/<uuid>/workspace/artifacts/
```

실패한 실행을 디버그하려면 worktree(`runs/<uuid>/workspace/`)가 보존된 상태로 남는다 — 직접 들어가서 게이트 스크립트를 수동 실행해 무엇이 막혔는지 확인 가능.

## 디자인 원칙

1. **게이트는 LLM 외부**: 종료 조건을 bash + 파일 시스템으로 결정. LLM의 "끝났어요" 자기보고를 신뢰하지 않음.
2. **Stage = 데이터**: 코드 변경 없이 마크다운/yaml/bash로 파이프라인 확장.
3. **격리**: 모든 실행이 자체 git worktree. 실험과 폐기가 자유롭다.
4. **재개 가능**: state.json + trace.jsonl로 중단 지점부터 이어서.
