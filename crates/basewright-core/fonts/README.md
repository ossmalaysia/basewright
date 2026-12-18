# Built-in document font

`BasewrightSans-Regular.ttf` and `BasewrightSans-Bold.ttf` are the faces Basewright draws
PDF documents with when the contract names none. They are Liberation Sans 2.x
(metric-compatible with Arial, so a PDF lines up with the HTML version), cut
down to Latin (Basic Latin, Latin-1, Latin Extended-A and common punctuation),
with hinting removed: about 22 KB each.

`BasewrightSans-Italic.ttf` and `BasewrightSans-BoldItalic.ttf` are derived the same
way from the locally installed LibreOffice distribution of Liberation Sans
2.1.5. Basewright uses them for opt-in italic text.

Licence: SIL Open Font License 1.1 (`OFL.txt`). Liberation and Arimo are
Reserved Font Names, so this modified version is renamed "Basewright Sans".

`make_fonts.py` remakes them (and the test-only CJK font in
`crates/basewright/tests-fixtures/test-cjk.ttf`, plain boxes drawn by the script):

    pip install fonttools
    python3 make_fonts.py crates/basewright-core/fonts crates/basewright/tests-fixtures/test-cjk.ttf
