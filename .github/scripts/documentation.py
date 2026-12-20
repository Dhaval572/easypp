"""Build the catalog guides with the easypp on PATH and check the published HTML."""

from html.parser import HTMLParser
from pathlib import Path
import shutil
import subprocess
import sys
from urllib.parse import unquote, urlsplit


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.anchors = set()
        self.links = []
        self.text = []
        self.feed(path.read_text(encoding="utf-8"))
        self.close()

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "id" in attrs:
            self.anchors.add(attrs["id"])
        if tag == "a" and "name" in attrs:
            self.anchors.add(attrs["name"])
        for attr in ("href", "src"):
            if attrs.get(attr):
                self.links.append((attrs[attr], attrs.get("class")))

    def handle_data(self, data):
        self.text.append(data)


def check_links(root, pages):
    for path, page in pages.items():
        for link, css in page.links:
            url = urlsplit(link)
            if url.scheme or url.netloc:
                continue
            target = (path.parent / unquote(url.path)).resolve() if url.path else path
            fragment = unquote(url.fragment)
            if not target.is_relative_to(root) or not target.is_file():
                raise SystemExit(f"{path}: missing local file for {link}")
            if fragment and target in pages and fragment not in pages[target].anchors:
                # Doxygen 1.18 emits alphabet shortcuts even on short, ungrouped lists.
                if css == "qindex" and link.startswith("#index_"):
                    continue
                raise SystemExit(f"{path}: missing anchor for {link}")


def check_site(project, config, expected):
    options = ["--config", f"docs/{config}"] if config else ["--tests"]
    subprocess.run(["easypp", "doc", *options], cwd=project, check=True)
    root = project / "build" / ("doc" if config else "doc-tests") / "html"
    pages = {path: Page(path) for path in root.rglob("*.html")}
    if root / "index.html" not in pages:
        raise SystemExit(f"{root}: missing index.html")
    for filename, snippets in expected.items():
        path = root / filename
        if path not in pages:
            raise SystemExit(f"{path}: missing reference page")
        text = " ".join("".join(pages[path].text).split())
        for snippet in snippets:
            if snippet not in text:
                raise SystemExit(f"{path}: missing {snippet!r}")
    check_links(root, pages)
    print(f"Checked {len(pages)} pages in {root}", flush=True)


def example(name):
    source = Path(sys.argv[1]) / name
    project = Path(sys.argv[2]).resolve() / source.name
    for folder in ("src", "docs"):
        shutil.copytree(source / folder, project / folder)
    return project


life = example("desktop/gtk/life")
check_site(
    life,
    "Doxyfile",
    {
        "index.html": ["std::swap(grid, next)", "CHECK(run(start, 48) == start)"],
        "namespacelife.html": ["step_serial", "Compute one generation in parallel"],
    },
)
check_site(
    life,
    None,
    {
        "life__test_8cpp.html": ["glider_moves_diagonally_and_wraps", "parallel_matches_serial"],
    },
)

store = example("networking/boost/asio-kv")
check_site(
    store,
    "conf.py",
    {
        "index.html": ["kv::make_del", "kv::make_keys", "no such key: name"],
        "api.html": ["kv::handle", "lexicographic order", "one Asio coroutine per connection"],
    },
)

tasks = example("desktop/qt/qt-tasks")
check_site(
    tasks,
    "tasks.qdocconf",
    {
        "index.html": ["QSignalSpy", "roundTripsJson", "copy.fromJson"],
        "tasklist.html": ["Properties", "Public Slots", "Signals", "one signal even when"],
    },
)
check_site(
    tasks,
    None,
    {
        "classTaskListTest.html": [
            "addsAndIgnoresBlankTitles",
            "tracksDoneTasks",
            "propertiesWorkThroughTheMetaObject",
            "roundTripsJson",
        ],
        "classWindowTest.html": ["resourcesAreLinkedIn", "addingThroughTheUi"],
    },
)
