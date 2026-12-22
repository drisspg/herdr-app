"""Tests of scripts/herdr-review: what a terminal inside can reach, and which processes it touches."""

import json
import os
import pathlib
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPTS = pathlib.Path(__file__).parent


def executable(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)


class Launcher(unittest.TestCase):
    """The launcher in a home of its own, whose person has a Herdr and a gh of theirs."""

    def setUp(self):
        self.home = pathlib.Path(tempfile.mkdtemp(prefix="herdr-review-")).resolve()
        self.addCleanup(shutil.rmtree, self.home)
        self.state = self.home / ".local/state/herdr-review"
        self.bin = self.home / ".local/bin"
        for name in ("herdr-app", "gh", "hc"):
            executable(self.bin / name, f'#!/bin/sh\necho "installed {name} $* token=$GH_TOKEN"\n')
        (self.home / ".zshrc").write_text('export PATH="$HOME/.local/bin:$PATH" FROM_ZSHRC=1\n')
        (self.home / ".zprofile").write_text("[[ -o interactive ]] || source ~/.zshrc\n")
        (self.home / ".gitconfig").write_text('[user]\n\tname = Person\n[url "org-26752604@github.com:meta/"]\n\tinsteadOf = git@github.com:meta/\n')
        self.environment = {"HOME": str(self.home), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "SHELL": "/bin/zsh", "USER": "person", "LOGNAME": "person", "TMPDIR": "/tmp"}

    def launcher(self, *arguments, **environment):
        return subprocess.run([SCRIPTS / "herdr-review", *arguments], env=self.environment | environment, capture_output=True, text=True, timeout=60)

    def inside(self, command, *shell, **environment):
        """What a command prints in a terminal: a shell with what the app and its core pass on."""
        shell = shell or ("/bin/zsh", "-lic")
        return subprocess.run([*shell, command], env=self.environment | {"ZDOTDIR": str(self.state / "shell")} | environment, capture_output=True, text=True, timeout=60)

    def test_every_shell_inside_finds_the_commands_of_this_app(self):
        self.launcher("isolate")
        for shell in (("/bin/zsh", "-lic"), ("/bin/zsh", "-lc"), ("/bin/zsh", "-ic"), ("/bin/zsh", "-c")):
            with self.subTest(shell=shell):
                found = self.inside("whence -p gh herdr-app hc; echo $HERDR_APP_HOME $HC_SESSION $PI_REVIEW_API_URL", *shell).stdout.splitlines()
                self.assertEqual(found, [*(f"{self.state}/bin/{name}" for name in ("gh", "herdr-app", "hc")), f"{self.home}/.config/herdr-review herdr-review http://127.0.0.1:43187"])
        # The person's own setup is still there, and shells inside shells are no different.
        self.assertEqual(self.inside("echo $FROM_ZSHRC; bash -c 'command -v gh'; zsh -lc 'whence -p gh'").stdout.splitlines(), ["1", f"{self.state}/bin/gh", f"{self.state}/bin/gh"])
        # What a program chooses for itself, such as a test with a home of its own, stays.
        self.assertEqual(self.inside("HERDR_APP_HOME=/scratch zsh -c 'echo $HERDR_APP_HOME'").stdout, "/scratch\n")

    def test_the_installed_gh_has_no_way_in(self):
        self.launcher("isolate")
        self.assertIn("token=herdr-review-is-read-only", self.inside("~/.local/bin/gh pr comment").stdout)
        self.assertIn("refused", self.inside("gh pr comment 1 --body hi").stderr)
        self.assertEqual(self.inside("gh pr view 1", HERDR_REVIEW_GH=str(self.bin / "gh")).stdout, "installed gh pr view 1 token=\n")

    def test_git_reads_github_and_cannot_push_to_it(self):
        self.launcher("isolate")
        self.assertEqual(self.inside("git config user.name").stdout, "Person\n")
        for remote in ("git@github.com:a/b.git", "https://github.com/a/b", "ssh://git@github.com/a/b", "org-26752604@github.com:a/b", "git@github.com:meta/b"):
            with self.subTest(remote=remote):
                repository = self.home / "repository"
                urls = self.inside(f"git init -q {repository}; cd {repository}; git remote add origin {remote}; git remote get-url origin; git remote get-url --push origin").stdout.splitlines()
                shutil.rmtree(repository)
                self.assertIn("github.com", urls[0])
                self.assertTrue(urls[1].startswith("herdr-review-refuses-to-push-to-github:"), urls)

    def test_the_core_is_started_with_the_environment_of_the_app(self):
        self.launcher("isolate")
        log = self.home / "log"
        executable(self.bin / "hc", f'#!/bin/sh\necho "$* home=$HERDR_APP_HOME zsh=$ZDOTDIR agent=$PI_AGENT_ID" >> {log}\n')
        self.inside("hc ls", "/bin/sh", "-c", PATH=f"{self.state}/bin:/usr/bin:/bin", PI_AGENT_ID="7")
        started, asked = log.read_text().splitlines()
        self.assertEqual(started, f"server start home={self.home}/.config/herdr-review zsh={self.state}/shell agent=")
        self.assertTrue(asked.startswith("ls "))
        self.assertIn("update it there", self.inside("hc update").stderr)

    def test_stop_leaves_other_processes_alone(self):
        self.state.mkdir(parents=True)
        server = self.home / "dist-server/server.js"
        executable(server, "import socket, sys, time\nlistener = socket.create_server(('127.0.0.1', 0))\nprint(listener.getsockname()[1], flush=True)\ntime.sleep(60)\n")
        for command in (["sleep", "60"], [sys.executable, str(server)]):
            with self.subTest(command=command):
                # A number from before a reboot, which something else has now: at worst another Pi Review.
                other = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)
                self.addCleanup(other.stdout.close)
                self.addCleanup(other.wait)
                self.addCleanup(other.kill)
                port = int(other.stdout.readline()) if str(server) in command else None
                (self.state / "server.pid").write_text(f"{other.pid} 43187\n")
                self.launcher("stop")
                time.sleep(0.5)
                self.assertIsNone(other.poll(), "it was stopped")
                if port:
                    (self.state / "server.pid").write_text(f"{other.pid} {port}\n")
                    self.launcher("stop")
                    other.wait(5)

    def test_start_takes_no_port_of_another_server(self):
        with socket.create_server(("127.0.0.1", 0)) as listener:
            for port in (listener.getsockname()[1], 43133):
                self.assertIn("another server's", self.launcher("start-server", HERDR_REVIEW_PORT=str(port)).stderr)

    def test_pages_come_from_this_server_only(self):
        for port in ("43187", "43188"):
            self.launcher("prepare-home", HERDR_REVIEW_PORT=port)
        settings = json.loads((self.home / ".config/herdr-review/settings.json").read_text())
        self.assertEqual(settings["native_view_origins"], ["http://127.0.0.1:43187", "http://127.0.0.1:43188"])
        self.assertEqual(settings["core"], f"{self.state}/bin/hc")


class Gh(unittest.TestCase):
    """The gh inside runs the forms that read and no others."""

    def runs(self, *arguments):
        with tempfile.TemporaryDirectory() as folder:
            gh = pathlib.Path(folder) / "gh"
            executable(gh, "#!/bin/sh\necho ran\n")
            result = subprocess.run([SCRIPTS / "herdr-review-gh", *arguments], env=os.environ | {"HERDR_REVIEW_GH": str(gh)}, capture_output=True, text=True, timeout=30)
        return result.stdout == "ran\n"

    def test_reads(self):
        query = "query=query($owner: String!) { repository(owner: $owner) { id } }"
        for arguments in [
            # The forms Pi Review uses.
            ["api", "/user"],
            ["api", "https://api.github.com/repos/a/b/issues/comments/1"],
            ["api", "/repos/a/b/contents/c?ref=d", "-H", "Accept: application/vnd.github.raw"],
            ["api", "--paginate", "--slurp", "notifications?per_page=100"],
            ["api", "repos/a/b/commits/c", "--jq", ".sha"],
            ["api", "--method", "GET", "search/issues"],
            ["api", "graphql", "-f", query, "-F", "owner=a", "-F", "number=1"],
            ["pr", "view", "1", "--repo", "a/b", "--comments"],
            ["pr", "diff", "1", "--repo", "a/b"],
            ["issue", "view", "1", "--repo", "a/b"],
            # More that agents use.
            ["api", "-X", "GET", "search/issues", "-f", "q=is:open"],
            ["api", "graphql", "-f", query, "-f", "search=a mutation in a title"],
            ["pr", "checks", "1"],
            ["run", "view", "1", "--log-failed"],
            ["search", "prs", "is:open"],
            ["auth", "status"],
        ]:
            with self.subTest(arguments=arguments):
                self.assertTrue(self.runs(*arguments))

    def test_writes_are_refused(self):
        mutation = "query=mutation { addStar(input: {starrableId: 1}) { clientMutationId } }"
        for arguments in [
            # The forms Pi Review uses.
            ["api", "/repos/a/b/pulls/1/reviews", "--method", "POST", "--input", "payload.json"],
            ["api", "--method", "DELETE", "/notifications/threads/1"],
            ["api", "graphql", "-f", mutation, "-f", "threadId=1"],
            # Forms an earlier version let through.
            ["api", "-iXPOST", "/repos/a/b/issues/1/comments"],
            ["api", "/repos/a/b/issues/1/comments", "-if", "body=hi"],
            ["api", "/repos/a/b/issues/1/comments", "-f", "body=use curl -X GET here"],
            ["api", "graphql", "-Fquery=@file"],
            ["auth", "token"],
            # The same in other clothes.
            ["api", "/repos/a/b/issues/1/comments", "-f", "body=hi"],
            ["api", "/repos/a/b/issues/1/comments", "--field=body=hi"],
            ["api", "-XGET", "-XPOST", "/repos/a/b/issues/1/comments"],
            ["api", "-X", "GET", "-X", "POST", "/repos/a/b/issues/1/comments"],
            ["api", "-X=POST", "/repos/a/b/issues/1/comments"],
            ["api", "--method=PATCH", "/repos/a/b/issues/1"],
            ["api", "/repos/a/b/issues/1", "-H", "X-HTTP-Method-Override: PATCH"],
            ["api", "graphql", "-F", "query=@file"],
            ["api", "graphql", "--input", "file"],
            ["api", "graphql", "-f", "query=query a { viewer { id } }\nmutation b { addStar(input: {}) { clientMutationId } }", "-f", "operationName=b"],
            ["api", "https://api.github.com/graphql", "-f", mutation],
            ["api", "https://api.github.com/repos/a/b/issues/1/comments", "-f", "body=hi"],
            ["auth", "status", "-t"],
            ["auth", "git-credential", "get"],
            ["pr", "comment", "1", "--body", "hi"],
            ["pr", "merge", "1"],
            ["-R", "a/b", "pr", "close", "1"],
            ["alias", "set", "x", "pr close"],
            [],
        ]:
            with self.subTest(arguments=arguments):
                self.assertFalse(self.runs(*arguments))


if __name__ == "__main__":
    unittest.main()
