# RPool 보호 점검과 용량 추세

기본 빌드의 `rpool protection`은 확인과 예측을 위한 명령이다. 공유 목록이나 백업을 변경하지 않는다. `trend --observe`만 지정한 전용 로컬 기록에 관측을 추가한다.

## 개발 옵션: 예약과 복구

**백업 도중 중단되거나 원본 PC를 사용할 수 없다면** 보호 센터에서 [중단된 백업 안내](RESTIC_READINESS.md#interrupted-backup-or-missing-original-pc)를 연다. 원래 PC에서는 등록한 저장소의 작업 기록과 잠금 흔적만 읽고, 원본이 없으면 로컬 조회 없이 안내를 진행한다. 잠금이 남은 원본을 강제로 열지 않는다. 선택적인 스냅샷 객체 수는 복원 가능한 백업 수가 아니다. 체크리스트는 승인이 아니며, 기록 확인 화면으로 이동해도 입력과 승인은 전달되지 않는다.

macOS와 Linux의 개발 빌드에서만 별도로 켤 수 있다. [상태 확인](RESTIC_READINESS.md)은 기록만 읽는다. [예약 실행](RESTIC_SCHEDULE.md)은 승인한 전용 로컬 저장소에서만 가능하며, 시스템 서비스 등록이나 자동 원격 전송은 하지 않는다. 실행기가 동작하지 않으면 예약 시각이 지나도 저장되지 않는다. AI의 restic 명령은 실행 기능이 켜져 있어도 조회 전용이다.

[저장소 전송](RESTIC_OPERATIONS.md)과 [새 환경 복구](RESTIC_RECOVERY.md)는 고정 SFTP 경로와 별도 승인이 필요하다. 예약 전용 저장소에서 곧바로 전송할 수 없다. 복구 기록을 확인하거나 저장소를 복구한 것만으로는 파일을 복원한 것이 아니다. 새 폴더에 지정한 시점의 파일을 복원하고 원본과 비교해야 한다.

## 로컬 restic 저장소 (2.29.0부터, 읽기 전용)

Windows에서는 스냅샷 목록과 검사만 지원한다. 증분 미리보기는 파일시스템 경계를 검증할 수 있는 macOS와 Linux에서만 제공한다.

보호 센터의 ‘로컬 restic 저장소’ 또는 `rpool protection restic`에서 별도로 설치한 restic 0.20.0을 사용한다. 저장소를 다른 작업이 사용하지 않을 때만 스냅샷 목록, 구조 검사, 전체 팩 검사와 증분 미리보기를 요청할 수 있다. 새 백업을 생성하거나 풀로 전송하지 않으며, RPool 자체 백업의 상태 점수나 복원 증거로 사용하지 않는다. [입력·검사 조건과 한계](RESTIC.md) 참조.

예약 시점은 [고정 사본](RESTIC_HANDOFF.md)을 만든 뒤 그 사본만 명시적으로 전송한다. 사본에는 선택 시점 이전의 이력과 암호화된 키 자료도 포함된다. 보호 센터에서는 사용자가 직접 켠 동안만 예약 상태를 반복 확인한다. [실패 알림](RESTIC_READINESS.md#local-alerts)은 누락·실패·결과 미확정을 구분하며 재전송이나 외부 통지를 하지 않는다.

## 공개 파일별 보호 부족

    rpool protection files my-pool
    rpool protection files my-pool --workspace /local/workspace --path docs/a.txt --check full

풀의 공개 세대를 선택한다. `--workspace`는 정확한 v6 바인딩·epoch를 선택하는 데만 사용한다. 마운트, 작업본, spool, 로컬 Library cache를 열거나 갱신하지 않는다. 모든 메타데이터 replica의 목록과 cloud migration journal이 확인돼야 하며, 부분 게시/대체된 migration 세대를 선택하지 않는다. 바인딩의 metadata roots 및 crypt 모드가 현재 공개 풀과 다르면 실패한다.

목록에 모든 replica가 있는 이벤트 tail, 또는 검증되고 head/chunk가 모든 replica의 목록에 있는 checkpoint의 이벤트만 사용한다. 일부에만 보이는 tail은 세어서 제외한다. compaction gate가 있는데 완전한 checkpoint 증거를 확인하지 못하면 이전 세대로 후퇴하지 않고 실패한다. 기존 namespace projection으로 삭제를 제외하고, 공개 충돌의 가시 복사본과 이동을 처리한다. 원자적인 원격 스냅샷은 아니다. 게시·세대 전환·compaction과 겹치면 다시 조회한다. 메타데이터는 각 replica의 존재 목록과 최소 한 복사본의 ID를 확인하는 방식이며, 모든 메타데이터 사본의 해시 scrub은 아니다.

기본 `size`는 원격 stat과 크기 확인, `full`은 shard 바이트를 읽어 BLAKE3 확인, `metadata`는 원격 shard를 읽지 않고 토폴로지만 평가한다. `full`은 트래픽/시간이 들며 넓은 풀에서는 먼저 `--path`로 한정한다. 파일 경로·revision·리포트 내 archive 번호와 필요한 그룹별 진단을 JSON으로 출력한다. shard 원격 주소·도메인명·오류 원문·내용은 자체 리포트에 넣지 않는다. 결과는 리포트이며 손상 항목이 있다는 이유만으로 종료 오류를 반환하지 않는다.

- `missing` / `bad_size` / `corrupt` / `unchecked`은 독립 집계다. provider 오류는 missing이 아니다. size 일치는 해시 검증이 아니다.
- pack의 파일 구간과 겹치는 data shard만 직접 의존하며, 동일 그룹의 다른 data/parity shard로 복구가 가능할 수 있다. 짧은 마지막 그룹의 가상 zero slot은 실물 결손으로 세지 않는다. 필요한 data shard를 직접 읽을 수 있으면 그룹 전체가 부족해도 그 member는 읽을 수 있다. 빈 파일은 payload 의존성이 없다.
- `barely`는 현재 증거로 읽을 수 있으나 확인된 그룹 여유가 0 이하인 경우다. `one_outage`는 확인된 공통 backing(crypt/alias 등) 또는 선언 실패 도메인 하나가 사라지는 모델이다. quota identity는 장애 격리의 증거가 아니다. 미선언 위치와 읽기 오류는 가능한 동시 손실로 보수적으로 평가한다. 같은 주소/확인된 이름 alias의 반복 slot을 별도로 표시한다. 별도 rclone 섹션 사이의 미선언 동거, 임의 암호화 경로 alias, 다중 장애는 확인해 주지 않는다.
- 해시 모드도 shard 내용의 manifest 일치만 검증한다. 전체 member를 복원해 member 해시와 대조하거나 parity를 재계산하지 않는다. `files_with_gaps`가 비어 있어도 지정한 확인 수준과 장애 모델을 넘는 보장이 아니다. archive scrub/repair와는 별도이며 아무것도 복구·변경하지 않는다.

## 7일·30일 용량 추세

    rpool protection trend my-pool --history /local/private/quota.jsonl --observe
    rpool protection trend my-pool --history /local/private/quota.jsonl

첫 명령은 기존 pool-capacity 진입점으로 실제 quota를 조회해 한 관측을 추가하고 분석한다. 두 번째는 로컬 파일만 분석한다. 한 파일은 한 풀 전용이며 처음부터 사용자가 경로를 지정해야 한다. 신뢰하는 로컬 디렉터리를 사용한다(Unix owner-only 파일, Windows는 private 디렉터리 ACL 사용). 행은 버전, 풀/계정집합 fingerprint, 관측 초, 총량/여유 바이트 또는 불완전 표지만 포함한다. 이름·경로·원문·비밀은 기록하지 않는다. fingerprint는 결정적이며, 이름 후보를 아는 사람에 대한 익명화 수단이 아니다.

관측 대상은 현재 기존 capacity 계산의 메타데이터 예약 차감 후, 선언된 동일 quota의 alias를 중복 제거한 물리 계정 quota이다. 전체 quota가 미확인인 조회는 불완전 행으로 남기고 0으로 채우지 않는다. 조회 자체가 실패하면 추가하지 않는다. 풀 이외 사용자의 저장소 변경도 이 값에 포함될 수 있고, 논리 namespace 사용량이나 실제 배치 가능한 여유는 아니다. quota 일부가 먼저 차면 풀 합계가 0에 도달하기 전에 쓰기를 거부할 수 있다.

UTC 기준, 오늘과 정확히 7/30일 전 날짜를 포함한다. 같은 날에는 마지막 관측을 쓰고, 관측하지 않은 날은 보간하지 않는다. 증가는 마지막 비교 구간의 첫날과 끝날 차를 실제 날짜 차로 나눈 값이다. 계정집합, 계정별 총 quota 또는 확인 가능 여부가 바뀌는 순간부터 새 비교 구간으로 처리한다(같은 날 되돌린 변화도 구분). 고갈 ETA는 오늘의 완전 관측, 윈도 절반 이상의 관측 간격과 충분한 비교 날짜, 양의 증가가 있을 때만 선형으로 계산한다. 오늘 예약 차감 후 남은 quota가 0이면 관측값 0일을 표시한다. ETA는 보장이나 upload admission 신호가 아니다.

`accounts`는 용량 그룹이 명시된 저장소별 7일·30일 추세다. 동일 그룹은 한 번만 세고, 식별자는 풀별 해시로 표시한다. 관측에서 사라졌다가 돌아온 저장소는 이전 구간을 이어 추정하지 않는다. 경로·실명은 저장하지 않는다.

같은 로컬 파일을 쓰는 이 명령끼리는 파일 잠금을 사용한다. 외부 편집·교체와 동시에 실행하지 않는다. 불완전한 마지막 행/잘못된 스키마에는 덧붙이지 않으며, 파일 크기 제한은 16 MiB이다. 오류 시 원본을 별도로 보존한 뒤 무결성을 확인하거나 새 기록을 시작한다. 자동 기록, 기존 config 변경, 스케줄링은 하지 않는다.
