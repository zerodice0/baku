import {intrinsics, importCamera, passGroup, renderPass, renderTake, renderNormalLayer, prepareLive} from "./render.js";
import {toBloodMotionEdit} from "./edit.js";

export function api(ctx) {
  if (ctx.phase === "plan") return {effects: ["read", "scene", "render", "fs_stage"]};
  return Object.freeze({intrinsics, importCamera, passGroup, renderPass, renderTake,
    renderNormalLayer, prepareLive, toBloodMotionEdit});
}
