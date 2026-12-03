"""Optional PyYAML syntax/shape check; `on` must retain its YAML spelling."""
import sys
import yaml

with open(sys.argv[1], encoding="utf-8") as stream:
    workflow = yaml.load(stream, Loader=yaml.BaseLoader)
assert set(workflow["on"]) == {"workflow_dispatch"}, "release must be dispatch-only"
jobs = workflow["jobs"]
assert set(jobs) == {"build", "publish"}, "release must be split into build and publish"
assert all(job["timeout-minutes"] for job in jobs.values()), "release jobs need a timeout"
assert workflow["permissions"] == {"contents": "read"}, "workflow default must be read-only"
assert "write" not in jobs["build"]["permissions"].values(), "build must be read-only"
assert jobs["publish"]["permissions"] == {"contents": "write"}, "publish needs only contents: write"
assert jobs["publish"]["needs"] == "build", "publish must wait for build"
checkouts = [s for s in jobs["build"]["steps"] if s.get("uses", "").startswith("actions/checkout@")]
assert checkouts and all(s["with"]["persist-credentials"] == "false" for s in checkouts), "checkout must not persist credentials"
assert not any(s.get("uses", "").startswith("actions/checkout@") for s in jobs["publish"]["steps"]), "publish must not check out"
print("PASS: PyYAML release syntax, dispatch-only trigger and job permissions")
