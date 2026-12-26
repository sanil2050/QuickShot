"""Opt-in Windows Blender add-on. Reads bounded scene data, never source code."""
bl_info = {"name": "QuickShot Scene Bridge", "author": "QuickShot",
           "version": (1, 0, 0), "blender": (4, 2, 0), "category": "3D View"}
import bpy
import bmesh
import os
import time
import math
import ctypes
import json
import re
from pathlib import Path

ROOT = Path(os.environ.get("LOCALAPPDATA") or (Path.home() / "AppData" / "Local")) / "QuickShot" / "Brain" / "Blender"
PID = os.getpid()
READY = ROOT / f"{PID}.ready"
FOREGROUND = ctypes.windll.user32.GetForegroundWindow
FOREGROUND.restype = ctypes.c_void_p
LAST = 0
ENABLED = False

def valid(obj):
    def vector(k, lo, hi):
        v = obj[k]
        return type(v) is list and len(v) == 3 and all(
            type(x) in (float, int) and math.isfinite(x) and lo <= x <= hi for x in v)
    return (type(obj) is dict and set(obj) == {"name","position","shape","scale","rotation","color"}
            and isinstance(obj["name"], str) and re.fullmatch(r"[a-zA-Z0-9 -]{1,24}",obj["name"])
            and obj["shape"] in ("sphere","cone","torus","cube","cylinder")
            and vector("position",-20,20) and vector("scale",0.01,10)
            and vector("rotation",-360,360) and vector("color",0,1))

def geometry(part):
    bm = bmesh.new()
    try:
        shape = part["shape"]
        if shape == "cube":
            bmesh.ops.create_cube(bm, size=2)
        elif shape == "sphere":
            bmesh.ops.create_uvsphere(bm,u_segments=32,v_segments=16,radius=1)
        elif shape == "torus":
            rings = []
            for i in range(36):
                a = math.tau*i/36
                ring = []
                for j in range(12):
                    b = math.tau*j/12
                    r = 0.8 + 0.2*math.cos(b)
                    ring.append(bm.verts.new((r*math.cos(a),r*math.sin(a),0.2*math.sin(b))))
                rings.append(ring)
            for i,row in enumerate(rings):
                for j,v in enumerate(row):
                    bm.faces.new((rings[i-1][j-1],row[j-1],v,rings[i-1][j]))
        else:
            bmesh.ops.create_cone(bm,cap_ends=True,segments=32,radius1=1,
                                  radius2=0 if shape=="cone" else 1,depth=2)
        mesh=bpy.data.meshes.new("QuickShot Mesh")
        bm.to_mesh(mesh)
        mesh.update()
        return mesh
    finally:
        bm.free()

def apply(data, lease):
    original_scene=bpy.context.scene
    parts=data["objects"]
    def active():
        return (lease.is_file() and not lease.is_symlink() and bpy.context.scene==original_scene and ENABLED and FOREGROUND()==data["hwnd"] and
                0 < data["until"]-time.time()*1000 <= 2000 and
                len(bpy.context.window_manager.windows)==1 and bpy.context.mode=="OBJECT")
    if not (active() and type(parts) is list and 1<=len(parts)<=32 and all(map(valid,parts))):
        return "rejected"
    scene=bpy.context.scene
    collection=bpy.data.collections.new("QuickShot Model")
    objects,meshes,materials=[],[],[]
    try:
        for p in parts:
            if not active():
                raise RuntimeError()
            mesh=geometry(p)
            meshes.append(mesh)
            obj=bpy.data.objects.new(p["name"],mesh)
            objects.append(obj)
            obj.location=p["position"]
            obj.scale=p["scale"]
            obj.rotation_euler=tuple(map(math.radians,p["rotation"]))
            mat=bpy.data.materials.new("QuickShot Color")
            materials.append(mat)
            mat.diffuse_color=(*p["color"],1)
            mesh.materials.append(mat)
            collection.objects.link(obj)
        if not active():
            raise RuntimeError()
        scene.collection.children.link(collection)
        bpy.context.view_layer.update()
        if not active() or not all(scene.objects.get(o.name)==o and len(o.data.vertices)>0 for o in objects):
            raise RuntimeError()
        return f"created {len(objects)}"
    except Exception:
        for o in objects:
            bpy.data.objects.remove(o,do_unlink=True)
        for mesh in meshes:
            if not mesh.users:
                bpy.data.meshes.remove(mesh)
        for mat in materials:
            if not mat.users:
                bpy.data.materials.remove(mat)
        bpy.data.collections.remove(collection)
        return "failed"

def tick():
    global LAST
    if not ENABLED:
        return None
    try:
        if time.monotonic()-LAST>1:
            READY.write_text("lease-v2",encoding="ascii")
            LAST=time.monotonic()
            for stale in ROOT.glob(f"{PID}-*.reply"):
                if time.time()-stale.stat().st_mtime>30 and not stale.is_symlink():
                    stale.unlink(missing_ok=True)
            for ext in ("lease", "out"):
                for orphan in ROOT.glob(f"{PID}-*.{ext}"):
                    if not orphan.is_symlink() and time.time()-orphan.stat().st_mtime>30:
                        orphan.unlink(missing_ok=True)
        for path in ROOT.glob(f"{PID}-*.json"):
            if not re.fullmatch(r"\d+-[0-9a-f]{32}\.json",path.name) or path.is_symlink():
                continue
            try:
                if path.stat().st_size>32768:
                    path.unlink(missing_ok=True)
                    continue
                try:
                    data=json.loads(path.read_text(encoding="utf8"))
                except (ValueError, UnicodeDecodeError):
                    path.unlink(missing_ok=True)
                    continue
                # Only the issuer may release the job lease. Removing it cancels an in-flight job.
                path.unlink()
                lease=path.with_suffix(".lease")
                result=apply(data,lease)
                if not lease.exists() and result in ("failed","rejected"):
                    result="cancelled"
                tmp=path.with_suffix(".out")
                tmp.write_text(result,encoding="ascii")
                tmp.replace(path.with_suffix(".reply"))
            except (OSError,ValueError,KeyError,TypeError):
                continue
    except OSError:
        return 1.0
    return 0.25

def stop():
    global ENABLED
    ENABLED=False
    if bpy.app.timers.is_registered(tick):
        bpy.app.timers.unregister(tick)
    READY.unlink(missing_ok=True)

class QUICKSHOT_OT_toggle(bpy.types.Operator):
    bl_idname="quickshot.toggle"
    bl_label="QuickShot Toggle Scene Bridge"
    bl_description="Allow local QuickShot primitive scene plans until disabled or Blender closes"
    def execute(self,context):
        global ENABLED
        if ENABLED:
            stop()
        else:
            ROOT.mkdir(parents=True,exist_ok=True)
            ENABLED=True
            bpy.app.timers.register(tick,persistent=True)
        self.report({"INFO"},"QuickShot bridge "+("enabled" if ENABLED else "disabled"))
        return {"FINISHED"}

def draw_quickshot(self, context):
    self.layout.operator("quickshot.toggle", text="QuickShot Toggle Scene Bridge", icon="CHECKMARK" if ENABLED else "LINKED")

def register():
    bpy.utils.register_class(QUICKSHOT_OT_toggle)
    bpy.types.VIEW3D_MT_object.append(draw_quickshot)

def unregister():
    stop()
    bpy.types.VIEW3D_MT_object.remove(draw_quickshot)
    bpy.utils.unregister_class(QUICKSHOT_OT_toggle)
