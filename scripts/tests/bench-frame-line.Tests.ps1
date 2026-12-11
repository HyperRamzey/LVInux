# The bench's frame-line regex against a line copied from the emitter
# (crates\lvinux-gpu\src\host\meter.rs, `Meter::frame`), so the pattern cannot drift from the
# line again: the script once looked for `lvinux_gpu::host` and for "without a host pipeline",
# neither of which the line has said for a long time.
#   Invoke-Pester .\scripts\tests
# ASCII only.
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$scripts = Split-Path -Parent $here
. (Join-Path $scripts 'frame-log.ps1')

Describe 'the bench frame-line regex' {
    It 'reads the line lvinux_gpu::host::meter prints' {
        # The text is the emitter's format string (meter.rs); the numbers stand in for its fields.
        $sample = '2026-12-09T12:00:00.000000Z  INFO lvinux_gpu::host::meter: 59.9 fps, 16.7 ms/frame (0.5 preparing: copies 1.2 ms 3.4 MB, textures 0.4 ms 5.6 MB; 15.0 on the GPU; 0.6 copying back 2.0 MB), 5123 draws/frame, dropped 7 draws or dispatches (3 being made) and 0 indirect (0 of all these left out on purpose: ray-tracing passes without the structure builder); heap buffers 1.0 passes 2.0 ms'
        $m = $FrameLineRegex.Match($sample)
        $m.Success | Should Be $true
        $m.Groups['fps'].Value | Should Be '59.9'
        $m.Groups['draws'].Value | Should Be '5123'
        $m.Groups['dropped'].Value | Should Be '7'
        $m.Groups['making'].Value | Should Be '3'
    }
}
