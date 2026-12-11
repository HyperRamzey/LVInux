# The 5-second frame line `lvinux_gpu::host::meter` prints (`Meter::frame`; its numbers are those
# of the last second's frames, and its text goes on after "being made)"). Shared by bench.ps1 and
# scripts\tests\bench-frame-line.Tests.ps1, so the pattern is checked against a line copied from
# the emitter instead of being kept in step by hand.
# ASCII only.
$FrameLinePattern = '^(?<ts>\S+Z)\s+INFO lvinux_gpu::host::meter: (?<fps>[\d.]+) fps, (?<ms>[\d.]+) ms/frame ' +
    '\((?<prep>[\d.]+) preparing: copies (?<copyms>[\d.]+) ms [\d.]+ MB, textures (?<texms>[\d.]+) ms [\d.]+ MB; ' +
    '(?<gpu>[\d.]+) on the GPU; (?<back>[\d.]+) copying back [\d.]+ MB\), (?<draws>\d+) draws/frame, ' +
    'dropped (?<dropped>\d+) draws or dispatches \((?<making>\d+) being made\)'
$FrameLineRegex = [regex]$FrameLinePattern
