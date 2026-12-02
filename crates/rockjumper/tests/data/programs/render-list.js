// A 3D renderer's render list and `projectObject` reduced, reused render items and an inlined
// six-argument `push`.
let nextId = 0;
class Layers { constructor() { this.mask = 1; } test(layers) { return (this.mask & layers.mask) !== 0; } }
class Vector4 { constructor() { this.x = 0; this.y = 0; this.z = 0; this.w = 1; }
  copy(v) { this.x = v.x; this.y = v.y; this.z = v.z; this.w = v.w; return this; }
  applyMatrix4(m) { const x = this.x, y = this.y, z = this.z, w = this.w; const e = m.elements;
    this.x = e[0] * x + e[4] * y + e[8] * z + e[12] * w; this.y = e[1] * x + e[5] * y + e[9] * z + e[13] * w;
    this.z = e[2] * x + e[6] * y + e[10] * z + e[14] * w; this.w = e[3] * x + e[7] * y + e[11] * z + e[15] * w; return this; } }
class Matrix4 { constructor() { this.elements = [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1]; } }
class Material { constructor(t) { this.id = nextId++; this.visible = true; this.transparent = t; this.transmission = 0; } }
class Geometry { constructor(n) { this.id = nextId++; this.groups = []; for (let i = 0; i < n; i++) this.groups.push({ materialIndex: i }); this.boundingSphere = { center: new Vector4() }; } }
class Object3D { constructor() { this.id = nextId++; this.visible = true; this.layers = new Layers(); this.children = []; this.matrixWorld = new Matrix4(); this.renderOrder = 0; this.frustumCulled = true; this.boundingSphere = undefined; } }
class Mesh extends Object3D { constructor(g, m) { super(); this.isMesh = true; this.geometry = g; this.material = m; } }
class Group extends Object3D { constructor() { super(); this.isGroup = true; } }
function WebGLRenderList() {
  const renderItems = []; let renderItemsIndex = 0; const opaque = []; const transmissive = []; const transparent = [];
  function init() { renderItemsIndex = 0; opaque.length = 0; transmissive.length = 0; transparent.length = 0; }
  function getNextRenderItem(object, geometry, material, groupOrder, z, group) {
    let renderItem = renderItems[renderItemsIndex];
    if (renderItem === undefined) { renderItem = { id: object.id, object, geometry, material, groupOrder, renderOrder: object.renderOrder, z, group }; renderItems[renderItemsIndex] = renderItem; }
    else { renderItem.id = object.id; renderItem.object = object; renderItem.geometry = geometry; renderItem.material = material; renderItem.groupOrder = groupOrder; renderItem.renderOrder = object.renderOrder; renderItem.z = z; renderItem.group = group; }
    renderItemsIndex++; return renderItem; }
  function push(object, geometry, material, groupOrder, z, group) {
    const renderItem = getNextRenderItem(object, geometry, material, groupOrder, z, group);
    if (material.transmission > 0.0) transmissive.push(renderItem); else if (material.transparent === true) transparent.push(renderItem); else opaque.push(renderItem); }
  function painterSortStable(a, b) { if (a.groupOrder !== b.groupOrder) return a.groupOrder - b.groupOrder; else if (a.renderOrder !== b.renderOrder) return a.renderOrder - b.renderOrder; else if (a.material.id !== b.material.id) return a.material.id - b.material.id; else if (a.z !== b.z) return a.z - b.z; else return a.id - b.id; }
  function sort() { if (opaque.length > 1) opaque.sort(painterSortStable); if (transparent.length > 1) transparent.sort(painterSortStable); }
  function finish() { for (let i = renderItemsIndex, il = renderItems.length; i < il; i++) { const r = renderItems[i]; if (r.id === null) break; r.id = null; r.object = null; r.geometry = null; r.material = null; r.group = null; } }
  return { opaque, transparent, transmissive, init, push, finish, sort }; }
const objects = { update(o) { return o.geometry; } };
const _frustum = { intersectsObject(o) { return (o.id & 7) !== 3; } };
const _vector4 = new Vector4(); const _projScreenMatrix = new Matrix4();
let currentRenderList = null;
function projectObject(object, camera, groupOrder, sortObjects) {
  if (object.visible === false) return;
  const visible = object.layers.test(camera.layers);
  if (visible) {
    if (object.isGroup) { groupOrder = object.renderOrder; }
    else if (object.isMesh) {
      if (!object.frustumCulled || _frustum.intersectsObject(object)) {
        const geometry = objects.update(object); const material = object.material;
        if (sortObjects) {
          if (object.boundingSphere !== undefined) { _vector4.copy(object.boundingSphere.center); }
          else { _vector4.copy(geometry.boundingSphere.center); }
          _vector4.applyMatrix4(object.matrixWorld).applyMatrix4(_projScreenMatrix);
        }
        if (Array.isArray(material)) {
          const groups = geometry.groups;
          for (let i = 0, l = groups.length; i < l; i++) { const group = groups[i]; const groupMaterial = material[group.materialIndex]; if (groupMaterial && groupMaterial.visible) currentRenderList.push(object, geometry, groupMaterial, groupOrder, _vector4.z, group); }
        } else if (material.visible) { currentRenderList.push(object, geometry, material, groupOrder, _vector4.z, null); }
      }
    }
  }
  const children = object.children;
  for (let i = 0, l = children.length; i < l; i++) projectObject(children[i], camera, groupOrder, sortObjects);
}
// A scene, groups of meshes, some with material arrays, some transparent, some invisible.
const mats = [new Material(false), new Material(true), new Material(false)]; mats[2].visible = false;
const scene = new Group(); const camera = new Object3D();
for (let g = 0; g < 8; g++) { const group = new Group(); group.renderOrder = g & 1; scene.children.push(group);
  for (let k = 0; k < 24; k++) { const geo = new Geometry(2 + (k % 3)); const m = (k % 4 === 0) ? [mats[0], mats[1], mats[2]] : mats[k % 3]; const mesh = new Mesh(geo, m); if (k % 7 === 0) mesh.visible = false; if (k % 5 === 0) mesh.boundingSphere = { center: new Vector4() }; mesh.matrixWorld.elements[14] = k * 0.5; group.children.push(mesh); } }
const list = WebGLRenderList(); let checksum = 0;
for (let frame = 0; frame < 3000; frame++) {
  currentRenderList = list; list.init(); mats[1].transparent = frame % 2 === 0; scene.children[frame % 8].children[frame % 24].visible = frame % 3 !== 0;
  projectObject(scene, camera, 0, true); list.finish(); list.sort();
  for (const item of list.opaque) { if (item.material === null || item.object === null) throw new Error("null in opaque at frame " + frame); checksum += item.material.id + item.z; }
  for (const item of list.transparent) { if (item.material === null) throw new Error("null in transparent at frame " + frame); checksum += item.material.id * 3; }
  checksum += list.opaque.length * 7 + list.transparent.length * 11;
}
print("render-list " + checksum);
