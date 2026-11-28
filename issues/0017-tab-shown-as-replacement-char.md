# 0017: Tabs in command lines show as U+FFFD
- Status: open
- Type: bug
- Opened: 2026-11-28
## Description
The terminal sanitiser replaces tabs like other control characters; `sh -c` and awk command lines often contain tabs.
## Acceptance criteria
- A tab renders as a space.
