import copy
import json
import os
import secrets

try:
    from core import rust_core_toolbox as toolbox
except ModuleNotFoundError:
    import rust_core_toolbox as toolbox


def _prepare_visual_python(
    template, visual_id, table_name, msg_measure, color_text_measure, color_bg_measure
):
    visual_data = copy.deepcopy(template)
    visual_data["name"] = visual_id
    _recursive_replace(visual_data, table_name, msg_measure, color_text_measure, color_bg_measure)
    return visual_data


def _prepare_visual_rust(
    template, visual_id, table_name, msg_measure, color_text_measure, color_bg_measure
):
    if not isinstance(template, dict):
        copy.deepcopy(template)["name"] = visual_id
    result = toolbox.execute(
        "pbip_inject_visual_payload",
        {
            "template": template,
            "visual_id": visual_id,
            "table_name": table_name,
            "msg_measure": msg_measure,
            "color_text_measure": color_text_measure,
            "color_bg_measure": color_bg_measure,
        },
    )
    return toolbox.require(result, dict, "visual payload")


def _recursive_replace(obj, table_name, msg_measure, color_text_measure, color_bg_measure):
    if isinstance(obj, dict):
        for key, value in obj.items():
            if key == "Entity" and value == "MB5B_Mensuales":
                obj[key] = table_name
            elif key == "Property":
                if value == "Color Alerta Texto":
                    obj[key] = color_text_measure
                elif value == "Color Alerta Fondo":
                    obj[key] = color_bg_measure
                elif "Alerta" in str(value) or "Mensaje" in str(value) or "Texto" in str(value):
                    if value != "Color Alerta Texto" and value != "Color Alerta Fondo":
                        obj[key] = msg_measure

            _recursive_replace(value, table_name, msg_measure, color_text_measure, color_bg_measure)
    elif isinstance(obj, list):
        for item in obj:
            _recursive_replace(item, table_name, msg_measure, color_text_measure, color_bg_measure)


class PBIPVisualInjector:
    def __init__(self, template_path: str):
        self.template_path = template_path
        self.template = self._load_template()

    def _load_template(self):
        try:
            with open(self.template_path, encoding="utf-8") as f:
                return json.load(f)
        except Exception as e:
            raise Exception(f"Failed to load visual template: {e}")

    def inject_visual(
        self,
        page_path: str,
        table_name: str,
        msg_measure: str,
        color_text_measure: str,
        color_bg_measure: str,
    ):
        visuals_dir = os.path.join(page_path, "visuals")
        if not os.path.exists(visuals_dir):
            os.makedirs(visuals_dir)

        visual_id = secrets.token_hex(10)

        replacements = (visual_id, table_name, msg_measure, color_text_measure, color_bg_measure)
        visual_data = toolbox.dispatch(
            "pbip_inject_visual_payload",
            lambda: _prepare_visual_python(self.template, *replacements),
            lambda: _prepare_visual_rust(self.template, *replacements),
        )

        visual_folder = os.path.join(visuals_dir, visual_id)
        os.makedirs(visual_folder, exist_ok=True)

        visual_file_path = os.path.join(visual_folder, "visual.json")
        with open(visual_file_path, "w", encoding="utf-8") as f:
            json.dump(visual_data, f, indent=2)

        print(f"Injected visual {visual_id} into {page_path}")
        return visual_id

    def remove_visuals(self, page_path: str):
        visuals_dir = os.path.join(page_path, "visuals")
        if not os.path.exists(visuals_dir):
            return 0

        removed_count = 0
        import shutil

        for folder_name in os.listdir(visuals_dir):
            folder_path = os.path.join(visuals_dir, folder_name)
            if os.path.isdir(folder_path):
                visual_json_path = os.path.join(folder_path, "visual.json")
                if os.path.exists(visual_json_path):
                    try:
                        with open(visual_json_path, encoding="utf-8") as f:
                            content = f.read()

                        if "Alerta_" in content and ("Mensaje" in content or "Fondo" in content):
                            print(f"Removing visual folder: {folder_path}")
                            shutil.rmtree(folder_path)
                            removed_count += 1
                    except Exception as e:
                        print(f"Error checking/removing visual {folder_path}: {e}")

        return removed_count
