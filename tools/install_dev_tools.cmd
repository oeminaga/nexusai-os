@echo off
setlocal
for %%I in ("%~dp0..") do set "ROOT=%%~fI"

where py >nul 2>nul
if errorlevel 1 goto try_python
py -3 "%ROOT%\tools\install_dev_tools.py" %*
exit /b %ERRORLEVEL%

:try_python
where python >nul 2>nul
if errorlevel 1 goto missing_python
python "%ROOT%\tools\install_dev_tools.py" %*
exit /b %ERRORLEVEL%

:missing_python
echo Python 3.10+ is required. Install it from https://www.python.org/downloads/ 1>&2
echo Enable "Add Python to PATH" or install the Python Launcher for Windows. 1>&2
exit /b 1
