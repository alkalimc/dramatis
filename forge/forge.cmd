@echo off
set "PYTHONPATH=%~dp0src"
if defined SERMO_PACKS set "PYTHONPATH=%PYTHONPATH%;%SERMO_PACKS%"
"%~dp0.venv\Scripts\python.exe" -m sermo_forge %*
