// SPDX-License-Identifier: GPL-2.0 OR MIT
#include <linux/dma-mapping.h>
#include <linux/fs.h>
#include <linux/idr.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/kref.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/slab.h>
#include <linux/stddef.h>
#include <linux/uaccess.h>

#include "gen/gemm0_regs.h"
#include "gemm.h"

#define DRV_NAME "gemm"

#define REG(name) offsetof(gemm0_regs_t, name)

/* Longer than any program that halts. */
#define TIMEOUT_MS 10000

static DEFINE_IDA(gemm_ida);

/* Freed once its device is removed and its last file closed. */
struct gemm {
	struct kref ref;
	void __iomem *regs;
	struct miscdevice misc;
	int id;
	char name[16];
	/* Held to use the device or its memory, which are not there once gone. */
	struct mutex lock;
	bool gone;
	void *mem;
	dma_addr_t dma;
	struct completion done;
};

static void gemm_free(struct kref *ref)
{
	kfree(container_of(ref, struct gemm, ref));
}

static irqreturn_t gemm_irq(int irq, void *data)
{
	struct gemm *g = data;

	complete(&g->done);
	return IRQ_HANDLED;
}

static int gemm_open(struct inode *inode, struct file *file)
{
	struct gemm *g = container_of(file->private_data, struct gemm, misc);

	kref_get(&g->ref);
	file->private_data = g;
	return 0;
}

static int gemm_release(struct inode *inode, struct file *file)
{
	struct gemm *g = file->private_data;

	kref_put(&g->ref, gemm_free);
	return 0;
}

static ssize_t gemm_read(struct file *file, char __user *to, size_t len,
			 loff_t *pos)
{
	struct gemm *g = file->private_data;
	ssize_t ret = -ENODEV;

	mutex_lock(&g->lock);
	if (!g->gone)
		ret = simple_read_from_buffer(to, len, pos, g->mem, GEMM_SIZE);
	mutex_unlock(&g->lock);
	return ret;
}

static ssize_t gemm_write(struct file *file, const char __user *from,
			  size_t len, loff_t *pos)
{
	struct gemm *g = file->private_data;
	ssize_t ret = -ENODEV;

	mutex_lock(&g->lock);
	if (!g->gone)
		ret = simple_write_to_buffer(g->mem, GEMM_SIZE, pos, from, len);
	mutex_unlock(&g->lock);
	return ret;
}

static int gemm_run(struct gemm *g, u32 prog)
{
	u32 status;

	if (prog >= GEMM_SIZE / 64)
		return -EINVAL;
	reinit_completion(&g->done);
	iowrite32(lower_32_bits(g->dma), g->regs + REG(BASE_LO));
	iowrite32(upper_32_bits(g->dma), g->regs + REG(BASE_HI));
	iowrite32(prog, g->regs + REG(PROG));
	iowrite32(GEMM0_REGS__CTRL__START_bm, g->regs + REG(CTRL));
	if (!wait_for_completion_timeout(&g->done, msecs_to_jiffies(TIMEOUT_MS)))
		return -ETIMEDOUT;
	status = ioread32(g->regs + REG(STATUS));
	iowrite32(status, g->regs + REG(STATUS));
	return status & GEMM0_REGS__STATUS__ERROR_bm ? -EIO : 0;
}

static long gemm_ioctl(struct file *file, unsigned int op, unsigned long arg)
{
	struct gemm *g = file->private_data;
	u32 prog;
	int ret;

	if (op != GEMM_RUN)
		return -ENOTTY;
	if (get_user(prog, (u32 __user *)arg))
		return -EFAULT;
	mutex_lock(&g->lock);
	ret = g->gone ? -ENODEV : gemm_run(g, prog);
	mutex_unlock(&g->lock);
	return ret;
}

static const struct file_operations gemm_fops = {
	.owner		= THIS_MODULE,
	.open		= gemm_open,
	.release	= gemm_release,
	.read		= gemm_read,
	.write		= gemm_write,
	.llseek		= default_llseek,
	.unlocked_ioctl	= gemm_ioctl,
};

static void gemm_free_irq_vectors(void *pdev)
{
	pci_free_irq_vectors(pdev);
}

static void gemm_put(void *data)
{
	struct gemm *g = data;

	ida_free(&gemm_ida, g->id);
	kref_put(&g->ref, gemm_free);
}

static int gemm_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	struct device *dev = &pdev->dev;
	struct gemm *g;
	int ret;

	g = kzalloc(sizeof(*g), GFP_KERNEL);
	if (!g)
		return -ENOMEM;
	kref_init(&g->ref);
	mutex_init(&g->lock);
	init_completion(&g->done);
	g->id = ida_alloc(&gemm_ida, GFP_KERNEL);
	if (g->id < 0) {
		ret = g->id;
		kfree(g);
		return ret;
	}
	ret = devm_add_action_or_reset(dev, gemm_put, g);
	if (ret)
		return ret;

	ret = pcim_enable_device(pdev);
	if (ret)
		return ret;
	ret = pcim_iomap_regions(pdev, BIT(0), DRV_NAME);
	if (ret)
		return ret;
	g->regs = pcim_iomap_table(pdev)[0];
	pci_set_master(pdev);
	ret = dma_set_mask_and_coherent(dev, DMA_BIT_MASK(64));
	if (ret)
		return ret;
	g->mem = dmam_alloc_coherent(dev, GEMM_SIZE, &g->dma, GFP_KERNEL);
	if (!g->mem)
		return -ENOMEM;

	ret = pci_alloc_irq_vectors(pdev, 1, 1, PCI_IRQ_MSIX);
	if (ret < 0)
		return ret;
	ret = devm_add_action_or_reset(dev, gemm_free_irq_vectors, pdev);
	if (ret)
		return ret;
	ret = devm_request_irq(dev, pci_irq_vector(pdev, 0), gemm_irq, 0,
			       DRV_NAME, g);
	if (ret)
		return ret;

	snprintf(g->name, sizeof(g->name), "gemm%d", g->id);
	g->misc = (struct miscdevice) {
		.minor = MISC_DYNAMIC_MINOR,
		.name = g->name,
		.fops = &gemm_fops,
		.parent = dev,
	};
	pci_set_drvdata(pdev, g);
	return misc_register(&g->misc);
}

static void gemm_remove(struct pci_dev *pdev)
{
	struct gemm *g = pci_get_drvdata(pdev);

	misc_deregister(&g->misc);
	mutex_lock(&g->lock);
	g->gone = true;
	mutex_unlock(&g->lock);
}

static const struct pci_device_id gemm_ids[] = {
	{ PCI_DEVICE(0x1234, 0x6e00) },
	{ }
};
MODULE_DEVICE_TABLE(pci, gemm_ids);

static struct pci_driver gemm_driver = {
	.name		= DRV_NAME,
	.id_table	= gemm_ids,
	.probe		= gemm_probe,
	.remove		= gemm_remove,
};
module_pci_driver(gemm_driver);

MODULE_DESCRIPTION("Driver for gemm0, a matrix multiply engine");
MODULE_LICENSE("Dual MIT/GPL");
