"""Device pipelines: train/search/persist and verified host-only inference.

The Make target creates the signed artifact with real scikit-learn and bakes only
its public ConfigVerify key into this test kernel. Boot 2 uses the same virtio
disk, proving that a locally fitted Pipeline and the signed host artifact both
survive reboot. No private key enters the guest.
"""
import pathlib
import re

from harness import QemuConsole, qemu_virt_argv
from stage_file import stage

ROOT = pathlib.Path(__file__).resolve().parents[3]
FIXTURES = ROOT / ".state" / "sklearn-pipeline-test"
DISK = FIXTURES / "disk.img"
HOST_MODEL = "/opt/nxmodels/host.nxsk.json"
KERNEL_MODEL = "/opt/nxmodels/kernel.nxsk.json"
LOCAL_MODEL = "/opt/nxmodels/local.json"


def boot(kernel, log, cpu_args, fresh=False):
    if fresh:
        with DISK.open("wb") as stream:
            stream.truncate(64 * 1024 * 1024)
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        mem="2048M",
        extra=[
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={DISK},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    return QemuConsole(argv, log)


def run(kernel, log, cpu_args):
    artifact = FIXTURES / "host.nxsk.json"
    signature = FIXTURES / "host.nxsk.json.sig"
    kernel_artifact = FIXTURES / "kernel.nxsk.json"
    kernel_signature = FIXTURES / "kernel.nxsk.json.sig"
    assert artifact.is_file() and signature.is_file(), "run make test-sklearn-pipeline first"
    assert kernel_artifact.is_file() and kernel_signature.is_file(), "missing SVC fixture"

    with boot(kernel, log, cpu_args, fresh=True) as con:
        con.boot(timeout=300)
        out = con.run("python -c import sklearn; print('SK_IMPORT_OK')", timeout=120)
        assert "SK_IMPORT_OK" in out, out[-500:]
        # Code written for real scikit-learn: submodule imports, stratified
        # split, score() and the report, on the device's own import path.
        # (Two short lines: the console line editor caps the line length.)
        compat = con.run(
            "python -c from sklearn.model_selection import train_test_split; from sklearn.pipeline import make_pipeline; from sklearn.preprocessing import StandardScaler; from sklearn.linear_model import LogisticRegression; X=[[0.,0.],[0.2,0.1],[0.1,0.3],[0.4,0.2],[3.,3.],[3.2,2.8],[3.5,3.3],[4.,3.8]]; y=[0,0,0,0,1,1,1,1]; a,b,c,d=train_test_split(X,y,test_size=0.25,random_state=42,stratify=y); m=make_pipeline(StandardScaler(),LogisticRegression(max_iter=50)).fit(a,c); print('COMPAT_OK',sorted(d),m.score(b,d))",
            timeout=300,
        )
        assert "COMPAT_OK [0, 1] 1.0" in compat, compat[-800:]
        report = con.run(
            "python -c import sklearn.ensemble; from sklearn.metrics import classification_report; m=sklearn.ensemble.RandomForestClassifier(n_estimators=2,random_state=1); print('REPORT_OK',m.get_params()['n_estimators'],'weighted avg' in classification_report([0,1,1],[0,1,0]))",
            timeout=300,
        )
        assert "REPORT_OK 2 True" in report, report[-800:]
        arrays = con.run(
            "python -c import numpy as np; from sklearn.neighbors import KNeighborsClassifier; from sklearn.naive_bayes import GaussianNB; A=np.array([[0.,0.],[0.2,0.1],[0.1,0.3],[3.,3.],[3.2,2.8],[3.5,3.3]]); b=np.array([0,0,0,1,1,1]); print('ARRAY_OK',A.shape,KNeighborsClassifier(n_neighbors=3).fit(A,b).predict([[0.1,0.1],[3.1,3.1]]),GaussianNB().fit(A,b).score(A,b))",
            timeout=300,
        )
        assert "ARRAY_OK (6, 2) [0.0, 1.0] 1.0" in arrays, arrays[-800:]
        # The device runs the native (_skaccel) tree-split, PCA, k-means and
        # Otsu paths; the expected values are the pure-Python ones from the
        # host MicroPython run of the same lines.
        accel = con.run(
            "python -c import sklearn; X=[[0.,0.],[0.2,0.1],[0.1,0.3],[0.4,0.2],[3.,3.],[3.2,2.8],[3.5,3.3],[4.,3.8]]; y=[0,0,0,0,1,1,1,1]; p=sklearn.PCA(1).fit(X); t=sklearn.DecisionTreeClassifier(max_depth=2).fit(X,y); k=sklearn.KMeans(2,random_state=0).fit(X); print('ACCEL_OK',round(p.explained_variance_ratio_[0],2),t.predict(X),sorted(round(c[0],1) for c in k.cluster_centers_))",
            timeout=300,
        )
        assert "ACCEL_OK 1.0 [0, 0, 0, 0, 1, 1, 1, 1] [0.2, 3.4]" in accel, accel[-800:]
        image = con.run("python -c import skimage; print('SKIMAGE_OK', skimage.filters.threshold_otsu([[0, 0, 255, 255],[10,20,240,250]]))", timeout=180)
        assert "SKIMAGE_OK 20.0" in image, image[-800:]
        con.run("fs acl set rw /opt/nxmodels", timeout=60)
        con.run("mkdir /opt/nxmodels", timeout=60)
        fit = con.run(
            "python -c import sklearn; X=[[0.,0.],[0.2,0.1],[0.1,0.3],[0.4,0.2],[3.,3.],[3.2,2.8],[3.5,3.3],[4.,3.8]]; y=[0,0,0,0,1,1,1,1]; p=sklearn.Pipeline([('scale',sklearn.StandardScaler()),('clf',sklearn.RandomForestClassifier(n_estimators=2,max_depth=2,random_state=7))]); p.fit(X,y); p.save('/opt/nxmodels/local.json'); print('LOCAL_FIT',p.predict([[0.,0.],[4.,4.]]))",
            timeout=300,
        )
        assert "LOCAL_FIT [0, 1]" in fit, fit[-800:]
        search = con.run(
            "python -c import sklearn; X=[[0.],[3.],[0.1],[3.1],[0.2],[3.2],[0.3],[3.3]]; y=[0,1,0,1,0,1,0,1]; p=sklearn.make_pipeline(sklearn.StandardScaler(),sklearn.LogisticRegression(max_iter=20)); s=sklearn.GridSearchCV(p,{'logisticregression__C':[0.1,1.]},cv=sklearn.KFold(n_splits=2,shuffle=True,random_state=42)).fit(X,y); print('SEARCH_OK',len(sklearn.cross_val_score(p,X,y,cv=sklearn.KFold(n_splits=2,shuffle=True,random_state=42))),s.best_params_)",
            timeout=300,
        )
        assert "SEARCH_OK 2" in search, search[-800:]
        stage(con, HOST_MODEL, artifact.read_bytes())
        stage(con, HOST_MODEL + ".sig", signature.read_bytes())
        signed = con.run(
            "python -c import sklearn; m=sklearn.load_model('/opt/nxmodels/host.nxsk.json',signed=True); print('SIGNED_OK',m.predict([[0.,0.],[4.,4.]]))",
            timeout=180,
        )
        assert "SIGNED_OK [0, 1]" in signed, signed[-800:]
        stage(con, KERNEL_MODEL, kernel_artifact.read_bytes())
        stage(con, KERNEL_MODEL + ".sig", kernel_signature.read_bytes())
        kernel_signed = con.run(
            "python -c import sklearn; m=sklearn.load_model('/opt/nxmodels/kernel.nxsk.json',signed=True); print('KERNEL_OK',m.predict([[0.,0.],[4.,4.]]))",
            timeout=180,
        )
        assert "KERNEL_OK [0, 1]" in kernel_signed, kernel_signed[-800:]
        unsigned = con.run(
            "python -c import sklearn; sklearn.load_model('/opt/nxmodels/host.nxsk.json')",
            timeout=120,
        )
        assert "ValueError" in unsigned and "origin" in unsigned, unsigned[-500:]
        audit = con.run("audit verify", timeout=120)
        assert "in-memory chain OK" in audit, audit[-500:]
        con.send_line("reboot")
        con.boot(timeout=300)
        restored = con.run(
            "python -c import sklearn; m=sklearn.load_model('/opt/nxmodels/local.json'); print('REBOOT_LOCAL',m.predict([[0.,0.],[4.,4.]]))",
            timeout=180,
        )
        assert "REBOOT_LOCAL [0, 1]" in restored, restored[-800:]
        restored_host = con.run(
            "python -c import sklearn; m=sklearn.load_model('/opt/nxmodels/host.nxsk.json',signed=True); print('REBOOT_HOST',m.predict([[0.,0.],[4.,4.]]))",
            timeout=180,
        )
        assert "REBOOT_HOST [0, 1]" in restored_host, restored_host[-800:]
        con.run("appendhex /opt/nxmodels/host.nxsk.json 20", timeout=60)
        tampered = con.run(
            "python -c import sklearn; sklearn.load_model('/opt/nxmodels/host.nxsk.json',signed=True)",
            timeout=120,
        )
        assert re.search(r"RuntimeError.*verification failed", tampered), tampered[-500:]
        audit = con.run("audit verify", timeout=120)
        assert "in-memory chain OK" in audit, audit[-500:]
