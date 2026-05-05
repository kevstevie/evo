# ralphlike (evo)

Pipeline-driven Claude Code 하네스. `src/`를 수정하면 사용자가 실행하는 `evo` 바이너리에는 즉시 반영되지 않으므로, **새 기능 구현이나 코드 수정 후에는 반드시 바이너리를 최신화**한다.

## 바이너리 최신화 (필수)

`src/`, `Cargo.toml`, `stages/`, `pipeline.yaml` 중 하나라도 수정하면 작업 마무리 단계에서 다음을 실행한다:

```bash
cargo install --path . --root ~/.local --force
```

- 설치 위치: `~/.local/bin/evo` (현재 사용자가 PATH로 잡고 있는 위치)
- `--force`: 버전이 같아도 덮어써서 최신 코드 반영
- `stages/`는 `include_dir!`로 빌드 타임에 임베드되므로 stage 파일을 고쳐도 재설치 필요

빌드만 검증할 때는 `cargo build --release` 로 충분하지만, 사용자가 다음 호출에서 새 동작을 보려면 install까지 수행해야 한다.

## 검증 순서

코드 변경 후:
1. `cargo test --quiet` — 단위 테스트 모두 통과
2. `cargo build --release` — 릴리스 빌드 성공
3. `cargo install --path . --root ~/.local --force` — `evo` 바이너리 갱신
4. 필요 시 `evo show` 등으로 스모크 체크

## 출력 형식

stderr LLM 스트림은 Claude Code 인터랙티브 출력과 동일한 시각 형식(`⏺` 도구·메시지, `⎿` 결과, `✻` thinking, `✓`/`✗` 결과)을 따른다. 렌더링 로직은 `src/runner/stream.rs`. 형식을 바꿀 때 해당 파일의 단위 테스트도 함께 갱신한다.
