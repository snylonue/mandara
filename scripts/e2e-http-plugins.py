#!/usr/bin/env python3
"""Exercise real HTTP plugins against isolated upstream and host servers.

Verify that catalog lookups, chapter retries and whole-file downloads keep
metadata and editions independent when adding content to existing books.
"""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--build", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    if args.build:
        subprocess.run(["bash", "scripts/build-plugins.sh"], cwd=root, check=True)
    subprocess.run(["cargo", "build", "-p", "mandara-server"], cwd=root, check=True)
    mock_port, host_port = port(), port()
    base = f"http://127.0.0.1:{host_port}/api"
    token = ""
    children = []
    with tempfile.TemporaryDirectory(prefix="mandara-http-e2e-") as tmp:
        try:
            mock_log = Path(tmp) / "mock.log"
            with mock_log.open("wb") as log:
                children.append(subprocess.Popen(["python3", "scripts/mock-source.py", str(mock_port)], cwd=root, stdout=log))
            env = os.environ | {"MANDARA_ADDR": f"127.0.0.1:{host_port}", "MANDARA_DB": f"{tmp}/library.db", "MANDARA_DATA_DIR": tmp, "MANDARA_JWT_SECRET": "isolated-e2e-secret-not-for-production", "MANDARA_PLUGINS_DIR": str(root / "plugins-built")}
            children.append(subprocess.Popen([str(root / "target/debug/mandara-server")], cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))

            def request(method, path, body=None, content_type="application/json", expected=None):
                data = json.dumps(body).encode() if isinstance(body, (dict, list)) else body
                headers = {"Content-Type": content_type, "Authorization": f"Bearer {token}"}
                req = urllib.request.Request(base + path, data=data, method=method, headers=headers)
                try:
                    with urllib.request.urlopen(req, timeout=30) as response:
                        result = response.read()
                        assert expected is None, f"{method} {path}: expected HTTP {expected}, got success"
                        return json.loads(result) if result else None
                except urllib.error.HTTPError as error:
                    if expected == error.code:
                        return None
                    raise AssertionError(f"{method} {path}: {error.code}: {error.read().decode()}") from error

            def import_book(source, book_id, **kwargs):
                return request("POST", "/books", {"metadata": {
                    "kind": "plugin", "source": source, "book_id": book_id,
                }, **kwargs})

            def attach(book_id, source, content_id):
                return request("POST", f"/books/{book_id}/files", {"content": {
                    "source": source, "content_id": content_id,
                }})

            def upload(path, descriptor):
                boundary = "mandara-test-boundary"
                data = (
                    f'--{boundary}\r\nContent-Disposition: form-data; name="descriptor"; filename="descriptor.json"\r\n'
                    f'Content-Type: application/json\r\n\r\n{json.dumps(descriptor)}\r\n'
                    f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="sample.txt"\r\n'
                    f'Content-Type: text/plain\r\n\r\n第一章 测试\n正文\r\n--{boundary}--\r\n'
                ).encode()
                return request("POST", path, data, f"multipart/form-data; boundary={boundary}")

            # Readiness is bounded; these are test-owned processes, not harness jobs.
            deadline = time.monotonic() + 30
            while True:
                assert all(p.poll() is None for p in children), "test server exited before readiness"
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{mock_port}/wiki/api/search", timeout=1):
                        pass
                    token = request("POST", "/auth/register", {"username": "e2e-admin", "password": "e2e-password"})["token"]
                    break
                except urllib.error.URLError:
                    if time.monotonic() > deadline:
                        raise AssertionError("servers did not become ready")
                    time.sleep(0.1)

            def register(source, config):
                instance = request("POST", "/plugins/instances", {"name": source, "wasm_file": source + ".wasm"})
                source_id = instance["id"]
                request("PUT", f"/plugins/{source_id}/config", {"config": config})
                return source_id

            wiki = register("wiki", {"base-url": f"http://127.0.0.1:{mock_port}/wiki", "page-size": 20})
            reader = register("reader", {"base-url": f"http://127.0.0.1:{mock_port}/reader", "max-chapters": 20})
            search = request("GET", f"/plugins/{wiki}/search?limit=3")
            assert len(search["items"]) == 3 and all(i["kind"] == "book" for i in search["items"])
            lookup = request("GET", f"/plugins/{reader}/lookup?q=r-9")
            assert [b["id"] for b in lookup["items"]] == ["r-alpha", "r-beta"]
            options = request("GET", f"/plugins/{reader}/content-options?q=r-9")
            assert [item["id"] for item in options] == ["r-alpha", "r-beta"]
            assert [item["id"] for item in request("GET", f"/plugins/{reader}/content-options?q=r-beta")] == ["r-beta"]
            assert request("GET", "/books") == []
            print("ok: series lookup and per-volume discovery write nothing")

            detail = import_book(wiki, "w-beta")
            assert detail["series"] and not detail["files"]
            book_id = detail["book"]["id"]
            file = attach(book_id, reader, "r-beta")
            assert detail["book"]["volume_no"] == 2
            assert file["external_id"] == "r-beta" and file["content_mode"] == "chapters"
            assert "volume_offset" not in file and "volume_no" not in file
            assert file["format"] == "plugin"  # Guest declares chapter content despite both capabilities.
            assert file["chapter_count"] == 2
            assert file["source"] == reader and file["label"] == "reader"
            request("PATCH", f"/plugins/instances/{reader}", {"name": "正文 / #1"})
            renamed = request("GET", f'/files/{file["id"]}')["file"]
            assert renamed["source"] == reader and renamed["label"] == "正文 / #1"
            # Acquisition queues chapter bodies. Join the writer before testing cached reads.
            chapter = request("POST", f'/files/{file["id"]}/chapters/0/retry')
            assert chapter["title"] == "第三章 觉醒"
            assert "mock-source.py" in chapter["content"]
            print("ok: selected metadata/content books stay independent; chapter zero is volume-local")

            hello = register("hello", {"site-name": "独立内容源"})
            content_only = attach(book_id, hello, "hello-content-2")
            assert content_only["book_id"] == book_id
            assert request("GET", f"/books/{book_id}")["book"] == detail["book"]
            assert content_only["external_id"] == "hello-content-2"
            assert content_only["content_mode"] == "chapters"
            assert request("GET", f'/files/{content_only["id"]}/chapters/2')["content"] == ""
            request("DELETE", f'/files/{content_only["id"]}')
            print("ok: content IDs attach without provider metadata lookup")

            series_id = detail["series"]["id"]
            request("PATCH", f"/series/{series_id}", {"title": "自定义系列"})
            request("PATCH", f"/books/{book_id}", {"title": "自定义书名"})
            def import_volumes(ids):
                return request("POST", f"/plugins/{wiki}/series", {"series_id": "w-9", "book_ids": ids})

            empty = import_volumes([])
            assert empty["members"] == [] and empty["series"]["volume_count"] == 1
            result = import_volumes(["w-beta", "w-alpha"])
            assert result["series"]["id"] == series_id and result["series"]["title"] == "自定义系列"
            assert result["series"]["volume_count"] == 2
            first = import_book(wiki, "w-alpha")
            assert first["series"]["title"] == "自定义系列" and first["files"] == []
            ids = {row["external_id"]: row["book_id"] for row in result["members"]}
            assert ids == {"w-alpha": first["book"]["id"], "w-beta": book_id}
            assert import_volumes(["w-beta"])["members"] == [{"external_id": "w-beta", "book_id": book_id}]
            reused = import_book(wiki, "w-beta", overrides={"title": "不应覆盖"})
            assert reused["book"]["title"] == "自定义书名" and reused["files"][0]["id"] == file["id"]
            assert request("POST", f'/books/{book_id}/refresh')["title"] == detail["book"]["title"]
            assert request("GET", f'/files/{file["id"]}/chapters/0')["content"] == chapter["content"]
            print("ok: selected series members map to local IDs and saved edits survive reuse")

            second = attach(book_id, reader, "r-alpha")
            assert second["id"] != file["id"]
            assert request("POST", f'/files/{second["id"]}/chapters/0/retry')["title"] == "第一章 相遇"
            request("POST", f'/books/{book_id}/refresh')
            details = request("GET", f'/books/{book_id}')
            assert {f["external_id"] for f in details["files"]} == {"r-alpha", "r-beta"}
            request("POST", f'/files/{second["id"]}/rebuild')
            assert request("GET", f'/files/{file["id"]}/chapters/0')["content"] == chapter["content"]
            request("DELETE", f'/files/{second["id"]}')
            assert request("GET", f'/files/{file["id"]}/chapters/0')["content"] == chapter["content"]
            request("POST", f'/files/{file["id"]}/content-source', {"content_source": reader}, expected=405)
            print("ok: multiple content items are independently selectable, refreshable and deletable")

            bare = upload("/books", {})
            assert bare["files"] == []
            uploaded = upload("/books", {"edition": {"label": "精校版"}})
            local = uploaded["files"][0]
            assert local["content_mode"] == "file"
            before = request("GET", f'/files/{local["id"]}/chapters/0')
            request("POST", f'/files/{local["id"]}/rebuild')
            assert request("GET", f'/files/{local["id"]}/chapters/0') == before
            uploaded_id = uploaded["book"]["id"]
            attached = upload(f"/books/{uploaded_id}/files", {})
            assert attached["book_id"] == uploaded_id and attached["id"] != local["id"]
            plugin = attach(uploaded_id, reader, "r-2")
            assert plugin["format"] == "epub"
            another = attach(book_id, reader, "r-2")
            assert another["id"] != plugin["id"]
            assert attach(uploaded_id, reader, "r-2") == plugin
            selections = [{"content_id": "r-2"}]
            imported = import_book(reader, "r-2", selected_contents=selections)
            assert import_book(reader, "r-2", selected_contents=selections) == imported
            # Three distinct local targets, no extra downloads for either reuse path.
            assert mock_log.read_text().count("GET /reader/api/books/r-2/download ") == 3
            print("ok: file-mode imports and attachments download once per target")
        finally:
            for child in reversed(children):
                if child.poll() is None:
                    child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


if __name__ == "__main__":
    main()
