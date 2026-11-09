//! План видеокарты (`GpuSetup`) байтами — для готовой программы (`flick build`): модуль
//! SPIR-V, описания ядер и шейдеров и где в памяти программы их массивы, текстуры и значения.

use std::collections::HashMap;

use gpu_code::{
    ArrayBinding, GpuProgram, KernelInterface, Sampling, ShaderInterface, ShaderSlot,
    TextureBinding,
};
use gpu_device::{Blending, Faces};
use intermediate_representation::ShaderStage;

use super::{GpuSetup, ImageFields, KernelPlan, ParameterPlan, ShaderPlan};
use crate::image_bytes::{Reader, Writer};

/// Типы в описаниях ядер и шейдеров — числа, векторы и структуры; функций и регионов
/// видеокарта не принимает.
const UNWRITABLE_TYPE: &str = "a video card value has a type that cannot be saved";

pub(super) fn encode(setup: &GpuSetup) -> Result<Vec<u8>, String> {
    let mut writer = Writer::default();
    write_program(&mut writer, &setup.program)?;
    let mut kernels: Vec<_> = setup.kernels.iter().collect();
    kernels.sort_by_key(|(function, _)| **function);
    writer.number(kernels.len() as u32);
    for (function, plan) in kernels {
        writer.number(*function as u32);
        writer.string(&plan.name);
        writer.number(plan.push_constant_size);
        write_parameters(&mut writer, &plan.parameters);
        writer.number(plan.binding_count as u32);
        writer.optional_number(plan.srgb_mask_offset);
    }
    let mut shaders: Vec<_> = setup.shaders.iter().collect();
    shaders.sort_by_key(|(function, _)| **function);
    writer.number(shaders.len() as u32);
    for (function, plan) in shaders {
        writer.number(*function as u32);
        writer.string(&plan.name);
        writer.wide(plan.items_offset);
        writer.byte(match plan.blending {
            Blending::Replace => 0,
            Blending::Alpha => 1,
            Blending::Add => 2,
        });
        writer.byte(match plan.faces {
            Faces::Both => 0,
            Faces::Front => 1,
        });
        write_parameters(&mut writer, &plan.parameters);
        writer.number(plan.binding_end as u32);
    }
    write_image_fields(&mut writer, setup.texture_fields);
    write_image_fields(&mut writer, setup.depth_fields);
    Ok(writer.bytes)
}

pub(super) fn decode(bytes: &[u8]) -> Result<GpuSetup, String> {
    let mut reader = Reader::new(bytes);
    let program = read_program(&mut reader)?;
    let kernel_count = reader.count()?;
    let mut kernels = HashMap::with_capacity(kernel_count);
    for _ in 0..kernel_count {
        let function = reader.number()? as usize;
        let plan = KernelPlan {
            name: reader.string()?,
            push_constant_size: reader.number()?,
            parameters: read_parameters(&mut reader)?,
            binding_count: reader.number()? as usize,
            srgb_mask_offset: reader.optional_number()?,
        };
        kernels.insert(function, plan);
    }
    let shader_count = reader.count()?;
    let mut shaders = HashMap::with_capacity(shader_count);
    for _ in 0..shader_count {
        let function = reader.number()? as usize;
        let name = reader.string()?;
        let items_offset = reader.wide()?;
        let blending = match reader.byte()? {
            0 => Blending::Replace,
            1 => Blending::Alpha,
            2 => Blending::Add,
            other => return Err(format!("the program has an unknown blending ({other})")),
        };
        let faces = match reader.byte()? {
            0 => Faces::Both,
            1 => Faces::Front,
            other => return Err(format!("the program has unknown faces ({other})")),
        };
        let plan = ShaderPlan {
            name,
            items_offset,
            blending,
            faces,
            parameters: read_parameters(&mut reader)?,
            binding_end: reader.number()? as usize,
        };
        shaders.insert(function, plan);
    }
    let texture_fields = read_image_fields(&mut reader)?;
    let depth_fields = read_image_fields(&mut reader)?;
    if !reader.is_at_end() {
        return Err("the video card plan has extra bytes at the end".to_string());
    }
    Ok(GpuSetup {
        program,
        kernels,
        shaders,
        texture_fields,
        depth_fields,
    })
}

fn write_program(writer: &mut Writer, program: &GpuProgram) -> Result<(), String> {
    writer.number(program.words.len() as u32);
    for word in &program.words {
        writer.number(*word);
    }
    writer.number(program.kernels.len() as u32);
    for kernel in &program.kernels {
        writer.string(&kernel.name);
        for size in kernel.group_size {
            writer.number(size);
        }
        write_arrays(writer, &kernel.arrays)?;
        write_textures(writer, &kernel.textures);
        writer.number(kernel.push_constant_size);
        write_numbers(writer, &kernel.value_offsets);
        writer.number(kernel.group_memory);
        writer.optional_number(kernel.srgb_mask_offset);
    }
    writer.number(program.shaders.len() as u32);
    for shader in &program.shaders {
        writer.string(&shader.name);
        writer.byte(match shader.stage {
            ShaderStage::Vertex => 0,
            ShaderStage::Fragment => 1,
        });
        write_slots(writer, &shader.inputs)?;
        write_slots(writer, &shader.outputs)?;
        write_textures(writer, &shader.textures);
        write_arrays(writer, &shader.arrays)?;
        writer.number(shader.push_constant_size);
        write_numbers(writer, &shader.value_offsets);
        writer.number(shader.input_stride);
        write_slots(writer, &shader.instance_inputs)?;
        writer.number(shader.instance_stride);
    }
    writer.number(program.shader_push_split);
    writer.number(program.shader_push_end);
    Ok(())
}

fn read_program(reader: &mut Reader) -> Result<GpuProgram, String> {
    let word_count = reader.count()?;
    let words = (0..word_count)
        .map(|_| reader.number())
        .collect::<Result<Vec<_>, _>>()?;
    let kernel_count = reader.count()?;
    let mut kernels = Vec::with_capacity(kernel_count);
    for _ in 0..kernel_count {
        kernels.push(KernelInterface {
            name: reader.string()?,
            group_size: [reader.number()?, reader.number()?, reader.number()?],
            arrays: read_arrays(reader)?,
            textures: read_textures(reader)?,
            push_constant_size: reader.number()?,
            value_offsets: read_numbers(reader)?,
            group_memory: reader.number()?,
            srgb_mask_offset: reader.optional_number()?,
        });
    }
    let shader_count = reader.count()?;
    let mut shaders = Vec::with_capacity(shader_count);
    for _ in 0..shader_count {
        let name = reader.string()?;
        let stage = match reader.byte()? {
            0 => ShaderStage::Vertex,
            1 => ShaderStage::Fragment,
            other => return Err(format!("the program has an unknown shader kind ({other})")),
        };
        shaders.push(ShaderInterface {
            name,
            stage,
            inputs: read_slots(reader)?,
            outputs: read_slots(reader)?,
            textures: read_textures(reader)?,
            arrays: read_arrays(reader)?,
            push_constant_size: reader.number()?,
            value_offsets: read_numbers(reader)?,
            input_stride: reader.number()?,
            instance_inputs: read_slots(reader)?,
            instance_stride: reader.number()?,
        });
    }
    Ok(GpuProgram {
        words,
        kernels,
        shaders,
        shader_push_split: reader.number()?,
        shader_push_end: reader.number()?,
    })
}

fn write_numbers(writer: &mut Writer, numbers: &[u32]) {
    writer.number(numbers.len() as u32);
    for number in numbers {
        writer.number(*number);
    }
}

fn read_numbers(reader: &mut Reader) -> Result<Vec<u32>, String> {
    let count = reader.count()?;
    (0..count).map(|_| reader.number()).collect()
}

fn write_type(
    writer: &mut Writer,
    value_type: &intermediate_representation::IrType,
) -> Result<(), String> {
    writer
        .ir_type(value_type)
        .ok_or_else(|| UNWRITABLE_TYPE.to_string())
}

fn write_slots(writer: &mut Writer, slots: &[ShaderSlot]) -> Result<(), String> {
    writer.number(slots.len() as u32);
    for slot in slots {
        writer.optional_number(slot.location);
        writer.string(&slot.field);
        write_type(writer, &slot.value_type)?;
        writer.number(slot.offset);
    }
    Ok(())
}

fn read_slots(reader: &mut Reader) -> Result<Vec<ShaderSlot>, String> {
    let count = reader.count()?;
    (0..count)
        .map(|_| {
            Ok(ShaderSlot {
                location: reader.optional_number()?,
                field: reader.string()?,
                value_type: reader.ir_type()?,
                offset: reader.number()?,
            })
        })
        .collect()
}

fn write_arrays(writer: &mut Writer, arrays: &[ArrayBinding]) -> Result<(), String> {
    writer.number(arrays.len() as u32);
    for array in arrays {
        writer.number(array.binding);
        write_type(writer, &array.element)?;
        writer.number(array.stride);
        writer.flag(array.is_written);
        writer.flag(array.is_atomic);
    }
    Ok(())
}

fn read_arrays(reader: &mut Reader) -> Result<Vec<ArrayBinding>, String> {
    let count = reader.count()?;
    (0..count)
        .map(|_| {
            Ok(ArrayBinding {
                binding: reader.number()?,
                element: reader.ir_type()?,
                stride: reader.number()?,
                is_written: reader.flag()?,
                is_atomic: reader.flag()?,
            })
        })
        .collect()
}

fn write_sampling(writer: &mut Writer, sampling: Sampling) {
    writer.flag(sampling.nearest);
    writer.flag(sampling.clamped);
}

fn read_sampling(reader: &mut Reader) -> Result<Sampling, String> {
    Ok(Sampling {
        nearest: reader.flag()?,
        clamped: reader.flag()?,
    })
}

fn write_textures(writer: &mut Writer, textures: &[TextureBinding]) {
    writer.number(textures.len() as u32);
    for texture in textures {
        writer.number(texture.binding);
        writer.flag(texture.is_written);
        writer.flag(texture.is_float);
        write_sampling(writer, texture.sampling);
    }
}

fn read_textures(reader: &mut Reader) -> Result<Vec<TextureBinding>, String> {
    let count = reader.count()?;
    (0..count)
        .map(|_| {
            Ok(TextureBinding {
                binding: reader.number()?,
                is_written: reader.flag()?,
                is_float: reader.flag()?,
                sampling: read_sampling(reader)?,
            })
        })
        .collect()
}

fn write_parameters(writer: &mut Writer, parameters: &[ParameterPlan]) {
    writer.number(parameters.len() as u32);
    for parameter in parameters {
        match parameter {
            ParameterPlan::Array {
                binding,
                items_offset,
                element_size,
                is_written,
            } => {
                writer.byte(0);
                writer.number(*binding as u32);
                writer.wide(*items_offset);
                writer.wide(*element_size);
                writer.flag(*is_written);
            }
            ParameterPlan::Texture {
                binding,
                width_offset,
                height_offset,
                texels_offset,
                is_written,
                is_float,
                sampling,
                levels_offset,
                srgb_offset,
            } => {
                writer.byte(1);
                writer.number(*binding as u32);
                writer.wide(*width_offset);
                writer.wide(*height_offset);
                writer.wide(*texels_offset);
                writer.flag(*is_written);
                writer.flag(*is_float);
                write_sampling(writer, *sampling);
                writer.optional_wide(*levels_offset);
                writer.optional_wide(*srgb_offset);
            }
            ParameterPlan::Value {
                push_offset,
                size,
                is_boolean,
            } => {
                writer.byte(2);
                writer.number(*push_offset);
                writer.wide(*size);
                writer.flag(*is_boolean);
            }
        }
    }
}

fn read_parameters(reader: &mut Reader) -> Result<Vec<ParameterPlan>, String> {
    let count = reader.count()?;
    (0..count)
        .map(|_| {
            Ok(match reader.byte()? {
                0 => ParameterPlan::Array {
                    binding: reader.number()? as usize,
                    items_offset: reader.wide()?,
                    element_size: reader.wide()?,
                    is_written: reader.flag()?,
                },
                1 => ParameterPlan::Texture {
                    binding: reader.number()? as usize,
                    width_offset: reader.wide()?,
                    height_offset: reader.wide()?,
                    texels_offset: reader.wide()?,
                    is_written: reader.flag()?,
                    is_float: reader.flag()?,
                    sampling: read_sampling(reader)?,
                    levels_offset: reader.optional_wide()?,
                    srgb_offset: reader.optional_wide()?,
                },
                2 => ParameterPlan::Value {
                    push_offset: reader.number()?,
                    size: reader.wide()?,
                    is_boolean: reader.flag()?,
                },
                other => {
                    return Err(format!(
                        "the program has an unknown argument kind ({other})"
                    ));
                }
            })
        })
        .collect()
}

fn write_image_fields(writer: &mut Writer, fields: Option<ImageFields>) {
    writer.flag(fields.is_some());
    let fields = fields.unwrap_or(ImageFields {
        width: 0,
        height: 0,
        points: 0,
        levels: None,
        srgb: None,
    });
    writer.wide(fields.width);
    writer.wide(fields.height);
    writer.wide(fields.points);
    writer.optional_wide(fields.levels);
    writer.optional_wide(fields.srgb);
}

fn read_image_fields(reader: &mut Reader) -> Result<Option<ImageFields>, String> {
    let is_present = reader.flag()?;
    let fields = ImageFields {
        width: reader.wide()?,
        height: reader.wide()?,
        points: reader.wide()?,
        levels: reader.optional_wide()?,
        srgb: reader.optional_wide()?,
    };
    Ok(is_present.then_some(fields))
}

#[cfg(test)]
mod tests {
    use super::*;
    use intermediate_representation::{IntegerType, IrType, StructId};

    #[test]
    fn plans_survive_their_bytes() {
        let sampling = Sampling {
            nearest: true,
            clamped: false,
        };
        let slot = ShaderSlot {
            location: Some(1),
            field: "color".to_string(),
            value_type: IrType::Vector(4),
            offset: 16,
        };
        let program = GpuProgram {
            words: vec![0x0723_0203, 7, 9],
            kernels: vec![KernelInterface {
                name: "gallery.Fill".to_string(),
                group_size: [8, 8, 1],
                arrays: vec![ArrayBinding {
                    binding: 0,
                    element: IrType::Array(Box::new(IrType::Struct(StructId(3)))),
                    stride: 12,
                    is_written: true,
                    is_atomic: false,
                }],
                textures: vec![TextureBinding {
                    binding: 1,
                    is_written: false,
                    is_float: true,
                    sampling,
                }],
                push_constant_size: 24,
                value_offsets: vec![0, 8],
                group_memory: 256,
                srgb_mask_offset: Some(20),
            }],
            shaders: vec![ShaderInterface {
                name: "gallery.Paint".to_string(),
                stage: ShaderStage::Fragment,
                inputs: vec![slot.clone()],
                outputs: vec![ShaderSlot {
                    location: None,
                    ..slot.clone()
                }],
                textures: Vec::new(),
                arrays: Vec::new(),
                push_constant_size: 80,
                value_offsets: vec![64],
                input_stride: 32,
                instance_inputs: vec![ShaderSlot {
                    value_type: IrType::Integer(IntegerType {
                        bits: 32,
                        is_signed: false,
                    }),
                    ..slot
                }],
                instance_stride: 4,
            }],
            shader_push_split: 64,
            shader_push_end: 128,
        };
        let setup = GpuSetup {
            program,
            kernels: HashMap::from([(
                5,
                KernelPlan {
                    name: "gallery.Fill".to_string(),
                    push_constant_size: 24,
                    parameters: vec![
                        ParameterPlan::Array {
                            binding: 0,
                            items_offset: 8,
                            element_size: 12,
                            is_written: true,
                        },
                        ParameterPlan::Texture {
                            binding: 1,
                            width_offset: 0,
                            height_offset: 8,
                            texels_offset: 16,
                            is_written: false,
                            is_float: true,
                            sampling,
                            levels_offset: Some(32),
                            srgb_offset: None,
                        },
                        ParameterPlan::Value {
                            push_offset: 8,
                            size: 4,
                            is_boolean: true,
                        },
                    ],
                    binding_count: 2,
                    srgb_mask_offset: Some(20),
                },
            )]),
            shaders: HashMap::from([(
                9,
                ShaderPlan {
                    name: "gallery.Paint".to_string(),
                    items_offset: 24,
                    blending: Blending::Alpha,
                    faces: Faces::Front,
                    parameters: Vec::new(),
                    binding_end: 0,
                },
            )]),
            texture_fields: Some(ImageFields {
                width: 0,
                height: 8,
                points: 16,
                levels: Some(24),
                srgb: Some(32),
            }),
            depth_fields: None,
        };
        let bytes = encode(&setup).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert_eq!(encode(&decoded).unwrap(), bytes);
        assert_eq!(decoded.kernels[&5].parameters.len(), 3);
        assert!(matches!(decoded.shaders[&9].blending, Blending::Alpha));
        assert_eq!(decoded.program.shaders[0].outputs[0].location, None);
        assert!(decoded.depth_fields.is_none());
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
    }
}
