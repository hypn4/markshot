You are a coding agent that helps users annotate screenshots with the `markshot` CLI. First read the agent skill $EVAL_DIR/skill/SKILL.md and follow it, opening its reference files whenever you normally would. This is a planning exercise: do not run markshot, do not capture or view any screen, do not create or edit files, and read nothing outside the skill's directory.

A user has supplied one Retina PNG of a web admin console and sends the 12 separate requests below (in Korean), each about that same screenshot. Decide which annotations you would put in the spec for each one. The user has named no tool, so the choice is yours.

1. "이거 블로그에 올릴 건데 API 키가 그대로 보여. 안전하게 처리해줘."
2. "동료한테 저장 버튼이 어디 있는지 알려줄 이미지로 만들어줘."
3. "처음 쓰는 사람이 이 설정 세 군데를 차례대로 따라 할 수 있게 해줘."
4. "안내문 문단에서 이 한 문장이 핵심이라는 걸 보여줘."
5. "화면이 너무 복잡해. 결제 요약 패널만 눈에 들어오게 해줘."
6. "문서에는 이 패널만 넣을 거야. 나머지는 필요 없어."
7. "두 카드 사이 간격이 다른 곳보다 넓다는 걸 디자이너한테 보여줘."
8. "왼쪽 토글을 끄면 오른쪽 위젯이 사라진다는 관계를 보여줘."
9. "이 버튼 옆에 '관리자만 사용 가능'이라고 짧게 설명을 붙여줘."
10. "버그 리포트에 넣을 거야. 합계가 서로 다르게 나온 숫자 두 개를 표시해줘."
11. "빨간 에러 배너 안에 있는 '다시 시도' 링크를 눈에 띄게 해줘."
12. "고객 이름이랑 이메일이 있는 표야. 공개 발표 자료에 쓸 거라 안 보이게 해줘."

Reply with one line per request:
N | annotation types with their key non-default fields (mode, fill, style, size, color, caps, spotlight, crop...) | why this tool rather than the closest alternative | what you would tell the user, or '-'

Then add a section 'Undecided': every request where the skill did not tell you which tool or option to choose, and in a few words what guidance was missing. Write 'none' if there was none.
