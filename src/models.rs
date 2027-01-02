use serde_json::{json, Value};

#[derive(Default)]
pub struct Choice {
    providers: Vec<Value>,
    provider: String,
    model: String,
    effort: String,
    composite: Value,
}

impl Choice {
    pub fn greet(&mut self, hello: &Value) {
        for (key, held) in [("model", &mut self.model), ("effort", &mut self.effort)] {
            *held = hello[key].as_str().unwrap_or_default().to_string();
        }
        self.composite = hello["composite"].clone();
    }

    pub fn learn(&mut self, catalog: &Value) {
        self.providers = catalog["providers"].as_array().cloned().unwrap_or_default();
        if let Some(active) = catalog["active"].as_str() {
            self.provider = active.to_string();
        }
    }

    pub fn unset(&self) -> bool {
        self.model.is_empty()
    }

    pub fn bare(&self) -> Option<&str> {
        let bare = self.rows().next().is_none() && !self.provider.is_empty();
        bare.then_some(&self.provider)
    }

    pub fn pick(&mut self, option: &str, value: &str) -> Option<Value> {
        let value = value.to_string();
        match option {
            "model" => {
                let (provider, model) = value.split_once('|')?;
                let ours = self.providers.iter().filter(|p| p["id"] == provider);
                let mut models = ours.flat_map(|p| p["models"].as_array().into_iter().flatten());
                models.find(|row| row["id"] == model)?;
                (self.provider, self.model) = (provider.to_string(), model.to_string());
                Some(json!({"type": "set_model", "provider": provider, "model": model}))
            }
            "effort" if self.efforts().contains(&value.as_str()) => {
                self.effort = value.clone();
                Some(json!({"type": "set_model", "effort": value}))
            }
            _ => None,
        }
    }

    fn rows(&self) -> impl Iterator<Item = &Value> {
        let ours = self.providers.iter().filter(|p| p["id"] == *self.provider);
        ours.flat_map(|p| p["models"].as_array().into_iter().flatten())
    }

    fn efforts(&self) -> Vec<&str> {
        let model = self.rows().find(|row| row["id"] == *self.model);
        let efforts = self.composite["efforts"].as_array();
        let efforts = efforts.or_else(|| model?["efforts"].as_array());
        efforts
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect()
    }

    pub fn options(&self) -> Value {
        if self.model.is_empty() {
            return json!([]);
        }
        let now = format!("{}|{}", self.provider, self.model);
        let mut groups = Vec::new();
        for provider in &self.providers {
            let id = provider["id"].as_str().unwrap_or_default();
            let models = provider["models"].as_array().into_iter().flatten();
            let models: Vec<Value> = models
                .map(|m| {
                    let model = m["id"].as_str().unwrap_or_default();
                    json!({"value": format!("{id}|{model}"), "name": m["name"]})
                })
                .collect();
            if !models.is_empty() {
                groups.push(json!({"group": id, "name": provider["name"], "options": models}));
            }
        }
        if !self.rows().any(|row| row["id"] == *self.model) {
            let only = json!([{"value": now, "name": self.model}]);
            groups.insert(0, json!({"group": "now", "name": "Now", "options": only}));
        }
        let options = match groups.as_mut_slice() {
            [only] => only["options"].take(),
            _ => json!(groups),
        };
        let mut all = vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": now,
            "options": options,
        })];
        let mut efforts = self.efforts();
        if !efforts.is_empty() {
            if !efforts.contains(&self.effort.as_str()) {
                efforts.insert(0, &self.effort);
            }
            let named = |effort: &&str| json!({"value": effort, "name": word(effort)});
            all.push(json!({
                "id": "effort",
                "name": "Thinking effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": self.effort,
                "options": efforts.iter().map(named).collect::<Vec<_>>(),
            }));
        }
        json!(all)
    }
}

fn word(effort: &str) -> String {
    match effort {
        "" => "Default".to_string(),
        "xhigh" => "XHigh".to_string(),
        _ => effort[..1].to_uppercase() + &effort[1..],
    }
}
