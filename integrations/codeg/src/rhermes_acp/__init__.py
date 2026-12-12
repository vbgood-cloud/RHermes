"""codeg → RHermes 的 ACP 入口转发器。

codeg 的自定义 Agent 只支持 npx / uvx / binary 三种分发方式，无法直接填写本地命令，
因此以 uvx 包的形式注册本入口，由它把 stdio 原样转发给部署目录里的 ``rhermes.exe acp``。

查找 rhermes.exe 的顺序：环境变量 ``RHermes_BIN`` → 默认部署目录 → ``PATH``。
"""

import os
import shutil
import subprocess
import sys

# AGENTS.md 约定的通用模式部署目录
DEFAULT_BIN = r"E:\ai\new\rhermes.exe"


def _rhermes_exe():
    env = os.environ.get("RHermes_BIN")
    if env and os.path.isfile(env):
        return env
    if os.path.isfile(DEFAULT_BIN):
        return DEFAULT_BIN
    return shutil.which("rhermes")


def main():
    argv = sys.argv[1:]

    exe = _rhermes_exe()
    if not exe:
        # stderr 不参与 ACP 协议，可以用来报错
        sys.stderr.write(
            "rhermes-acp: 找不到 rhermes.exe（请设置环境变量 RHermes_BIN）\n"
        )
        return 127

    # codeg 用 `--version` 探测已安装版本，同样转发给 rhermes，避免版本号在这里重复维护
    command = [exe, "--version"] if argv == ["--version"] else [exe, "acp", *argv]

    # 不捕获 stdio：子进程直接继承 codeg 接过来的 stdin / stdout / stderr
    return subprocess.call(command)


if __name__ == "__main__":
    sys.exit(main())
