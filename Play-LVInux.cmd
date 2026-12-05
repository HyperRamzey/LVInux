@echo off
setlocal EnableExtensions DisableDelayedExpansion
if not "%~1"=="" if /i not "%~1"=="pareto-residency" (
  echo Usage: Play-LVInux.cmd pareto-residency 1>&2
  exit /b 2
)
if not defined LVINUX_GAME_DIR set "LVINUX_GAME_DIR=%~dp0..\GTA6.Xbox.v1.0.2.1"
if not exist "%LVINUX_GAME_DIR%\game_scarlett_master.exe" (
  echo Set LVINUX_GAME_DIR to your own dump folder containing game_scarlett_master.exe. 1>&2
  exit /b 2
)
set "runner=%~dp0lvinux-3d-rtx-pareto-residency.exe"
if not exist "%runner%" set "runner=%~dp0target\release\lvinux.exe"
if not exist "%runner%" (
  echo Extract the Windows release or run cargo build --release --locked -p lvinux. 1>&2
  exit /b 2
)
if not defined LVINUX_AMBIENT_AIR set "LVINUX_AMBIENT_AIR=1.5"
if not defined LVINUX_CACHE_DIR if defined LVINUX_HOME set "LVINUX_CACHE_DIR=%LVINUX_HOME%\cache-pareto"
if not defined LVINUX_CACHE_DIR set "LVINUX_CACHE_DIR=%LOCALAPPDATA%\LVInux\cache-pareto"
if not defined LVINUX_TEXTURE_NO_WAIT set "LVINUX_TEXTURE_NO_WAIT=1"
if not defined LVINUX_RELAY set "LVINUX_RELAY=2"
if not defined LVINUX_WIDE_BACK set "LVINUX_WIDE_BACK=1"
if not defined LVINUX_CARD_REHASH_RUNS set "LVINUX_CARD_REHASH_RUNS=1"
if not defined LVINUX_JOIN_COPIES set "LVINUX_JOIN_COPIES=1"
if not defined LVINUX_INDIRECT_WINDOW set "LVINUX_INDIRECT_WINDOW=1"
if not defined LVINUX_RELAY_COPY set "LVINUX_RELAY_COPY=1"
if not defined LVINUX_CARD_STEPS set "LVINUX_CARD_STEPS=2"
if not defined LVINUX_INDIRECT_BATCH set "LVINUX_INDIRECT_BATCH=2"
if not defined LVINUX_MAP_THREADS set "LVINUX_MAP_THREADS=1"
if not defined LVINUX_CARD_AWAKE set "LVINUX_CARD_AWAKE=0"
if not defined LVINUX_SHOW_AFTER set "LVINUX_SHOW_AFTER=1"
if not defined LVINUX_AMBIENT set "LVINUX_AMBIENT=0.8"
if not defined LVINUX_THIN set "LVINUX_THIN=1"
if not defined LVINUX_JOIN_PARTS set "LVINUX_JOIN_PARTS=8"
if not defined LVINUX_UPLOAD_AHEAD set "LVINUX_UPLOAD_AHEAD=1"
if not defined LVINUX_LEVELS_ON_DEMAND set "LVINUX_LEVELS_ON_DEMAND=1"
if not defined LVINUX_CARD_BUFFERS_MIN_KB set "LVINUX_CARD_BUFFERS_MIN_KB=64"
if not defined LVINUX_LOG if not defined RUST_LOG set "LVINUX_LOG=warn"
"%runner%" run "%LVINUX_GAME_DIR%\game_scarlett_master.exe" --console series-s --execute
exit /b %errorlevel%
